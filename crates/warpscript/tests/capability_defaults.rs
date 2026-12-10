// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Capability precedence and list results through the public stack API.

use std::error::Error;
use std::rc::Rc;

use indexmap::IndexMap;
use warpscript::stack::TokenResolver;
use warpscript::{Stack, Value};

struct Tokens;

impl TokenResolver for Tokens {
    fn token_attributes(&self, token: &str) -> Option<IndexMap<String, String>> {
        match token {
            "first" => Some(IndexMap::from([
                (".cap:shared".into(), "first".into()),
                (".cap:only-token".into(), "token".into()),
                ("ordinary".into(), "ignored".into()),
            ])),
            "second" => Some(IndexMap::from([(".cap:shared".into(), "second".into())])),
            "limit" => Some(IndexMap::from([(".cap:maxops".into(), "10000".into())])),
            "plain" => Some(IndexMap::from([("ordinary".into(), "ignored".into())])),
            "empty" => Some(IndexMap::new()),
            _ => None,
        }
    }
}

fn configured_stack() -> Stack {
    let mut stack = Stack::new();
    stack.install_default_capabilities(IndexMap::from([
        ("shared".into(), "default".into()),
        ("only-default".into(), "default-only".into()),
    ]));
    stack.set_token_resolver(Some(Rc::new(Tokens)));
    stack
}

fn map(entries: &[(&str, Value)]) -> Value {
    Value::map(
        entries
            .iter()
            .map(|(name, value)| (Value::from(*name), value.clone()))
            .collect(),
    )
}

fn run(stack: &mut Stack, script: &str) -> Result<Value, Box<dyn Error>> {
    stack.exec_checked(script)?;
    Ok(stack.pop()?)
}

#[test]
fn token_grants_override_defaults_until_deleted() -> Result<(), Box<dyn Error>> {
    let mut stack = configured_stack();
    assert_eq!(stack.capability("shared"), Some("default"));
    stack.exec_checked("'first' CAPADD 'second' CAPADD")?;
    assert_eq!(stack.capability("shared"), Some("first"));
    assert_eq!(run(&mut stack, "'shared' CAPGET")?, Value::from("first"));
    assert_eq!(run(&mut stack, "'shared' CAPCHECK")?, Value::Boolean(true));
    assert_eq!(stack.capability("ordinary"), None);

    stack.exec_checked("'shared' CAPDEL")?;
    assert_eq!(stack.capability("shared"), Some("default"));
    assert_eq!(run(&mut stack, "'shared' CAPCHECK")?, Value::Boolean(true));
    stack.exec_checked("'second' CAPADD")?;
    assert_eq!(stack.capability("shared"), Some("second"));
    stack.exec_checked("[ 'shared' 123 'only-token' ] CAPDEL")?;
    assert_eq!(stack.capability("shared"), Some("default"));
    assert_eq!(stack.capability("only-token"), None);
    stack.exec_checked("'first' CAPADD NULL CAPDEL")?;
    assert_eq!(stack.capability("shared"), Some("default"));
    assert_eq!(stack.capability("only-token"), None);
    Ok(())
}

#[test]
fn defaults_can_be_installed_or_updated_without_overwriting_grants() {
    let mut stack = Stack::new();
    stack
        .capabilities_mut()
        .insert("shared".into(), "grant".into());
    stack.install_default_capabilities(IndexMap::from([("shared".into(), "first-default".into())]));
    stack.install_default_capabilities(IndexMap::from([("shared".into(), "new-default".into())]));
    assert_eq!(stack.capability("shared"), Some("grant"));
    stack.capabilities_mut().shift_remove("shared");
    assert_eq!(stack.capability("shared"), Some("new-default"));
}

#[test]
fn requested_names_distinguish_absent_and_empty_grant_containers() -> Result<(), Box<dyn Error>> {
    let mut stack = configured_stack();
    let requested = "[ 'missing' 'shared' 42 'only-default' 'missing' ] CAPGET";
    assert_eq!(
        run(&mut stack, requested)?,
        map(&[
            ("shared", Value::from("default")),
            ("only-default", Value::from("default-only"))
        ])
    );
    stack.exec_checked("'plain' CAPADD 'empty' CAPADD 'missing' CAPDEL NULL CAPDEL")?;
    assert_eq!(
        run(&mut stack, requested)?,
        map(&[
            ("shared", Value::from("default")),
            ("only-default", Value::from("default-only"))
        ])
    );
    stack.exec_checked("'first' CAPADD NULL CAPDEL")?;
    let result = run(&mut stack, requested)?;
    assert_eq!(
        result,
        map(&[
            ("missing", Value::Null),
            ("shared", Value::from("default")),
            ("only-default", Value::from("default-only"))
        ])
    );
    let Value::Map(entries) = result else {
        return Err("CAPGET should produce a map".into());
    };
    assert_eq!(
        entries.borrow().keys().cloned().collect::<Vec<_>>(),
        vec![
            Value::from("missing"),
            Value::from("shared"),
            Value::from("only-default")
        ],
        "list results must retain requested-name order"
    );
    Ok(())
}

#[test]
fn all_capabilities_merge_grants_and_defaults() -> Result<(), Box<dyn Error>> {
    let mut stack = configured_stack();
    let expected_defaults = map(&[
        ("shared", Value::from("default")),
        ("only-default", Value::from("default-only")),
    ]);
    assert_eq!(run(&mut stack, "NULL CAPGET")?, expected_defaults);
    assert_eq!(run(&mut stack, "[] CAPGET")?, expected_defaults);
    stack.exec_checked("'first' CAPADD")?;
    let expected = map(&[
        ("shared", Value::from("first")),
        ("only-token", Value::from("token")),
        ("only-default", Value::from("default-only")),
    ]);
    assert_eq!(run(&mut stack, "NULL CAPGET")?, expected);
    assert_eq!(run(&mut stack, "[] CAPGET")?, expected);
    stack.exec_checked("NULL CAPDEL")?;
    assert_eq!(run(&mut stack, "NULL CAPGET")?, expected_defaults);
    Ok(())
}

#[test]
fn guard_restores_or_exports_grants_without_changing_defaults() -> Result<(), Box<dyn Error>> {
    let mut stack = configured_stack();
    stack.exec_checked("<% 'first' CAPADD %> GUARD")?;
    assert_eq!(stack.capability("shared"), Some("default"));
    assert_eq!(run(&mut stack, "[ 'missing' ] CAPGET")?, map(&[]));
    stack.exec_checked("<% 'first' CAPADD 'shared' CAPEXPORT %> GUARD")?;
    assert_eq!(stack.capability("shared"), Some("first"));
    stack.exec_checked("<% 'shared' CAPDEL %> GUARD")?;
    assert_eq!(stack.capability("shared"), Some("first"));
    stack.exec_checked("<% 'shared' CAPDEL 'shared' CAPEXPORT %> GUARD")?;
    assert_eq!(stack.capability("shared"), Some("default"));
    assert_eq!(
        run(&mut stack, "[ 'missing' ] CAPGET")?,
        map(&[("missing", Value::Null)])
    );
    Ok(())
}

#[test]
fn guard_export_without_a_container_does_not_create_one() -> Result<(), Box<dyn Error>> {
    let mut stack = configured_stack();
    stack.exec_checked("<% 'missing' CAPEXPORT %> GUARD")?;
    assert_eq!(
        run(&mut stack, "[ 'missing' ] CAPGET")?,
        map(&[]),
        "exporting without grants must not create a container"
    );
    Ok(())
}

#[test]
fn guard_export_of_deleted_grant_creates_a_container() -> Result<(), Box<dyn Error>> {
    let mut stack = configured_stack();
    stack.exec_checked("<% 'first' CAPADD 'shared' CAPDEL 'shared' CAPEXPORT %> GUARD")?;
    assert_eq!(
        run(&mut stack, "[ 'missing' 'shared' ] CAPGET")?,
        map(&[("missing", Value::Null), ("shared", Value::from("default"))]),
        "exporting from a container must preserve its presence"
    );
    Ok(())
}

#[test]
fn nested_guard_without_container_does_not_propagate_exports() -> Result<(), Box<dyn Error>> {
    let mut stack = configured_stack();
    stack
        .exec_checked("<% NULL CAPEXPORT <% 'shared' CAPEXPORT %> GUARD 'first' CAPADD %> GUARD")?;
    assert_eq!(
        stack.capability("shared"),
        Some("default"),
        "an inner guard without a capability container must not export to its caller"
    );
    assert_eq!(
        run(&mut stack, "[ 'missing' ] CAPGET")?,
        map(&[("missing", Value::Null)]),
        "the outer token grant keeps the capability container present"
    );
    Ok(())
}

#[test]
fn failed_guard_restores_grants_and_their_presence() -> Result<(), Box<dyn Error>> {
    let mut stack = configured_stack();
    let error = stack
        .exec_checked("<% 'first' CAPADD 'shared' CAPEXPORT FAIL %> GUARD")
        .expect_err("a failing guard must report an error");
    assert!(error.to_string().contains("Exception in GUARDed macro."));
    assert_eq!(stack.capability("shared"), Some("default"));
    assert_eq!(run(&mut stack, "[ 'missing' ] CAPGET")?, map(&[]));

    stack.exec_checked("'first' CAPADD")?;
    let error = stack
        .exec_checked("<% 'shared' CAPDEL 'shared' CAPEXPORT FAIL %> GUARD")
        .expect_err("a failing guard must not export a revocation");
    assert!(error.to_string().contains("Exception in GUARDed macro."));
    assert_eq!(stack.capability("shared"), Some("first"));
    Ok(())
}

#[test]
fn limit_functions_use_the_grant_then_fall_back_to_the_default() -> Result<(), Box<dyn Error>> {
    let mut stack = Stack::new();
    stack.install_default_capabilities(IndexMap::from([("maxops".into(), "1000".into())]));
    stack.set_token_resolver(Some(Rc::new(Tokens)));
    let error = stack
        .exec_checked("5000 MAXOPS")
        .expect_err("the default limit must apply");
    assert!(error.to_string().contains("cannot extend limit past 1000"));
    stack.exec_checked("'limit' CAPADD 5000 MAXOPS")?;
    assert_eq!(stack.limits.max_ops, 5000);
    stack.exec_checked("'maxops' CAPDEL")?;
    let error = stack
        .exec_checked("5000 MAXOPS")
        .expect_err("the default must apply after CAPDEL");
    assert!(error.to_string().contains("cannot extend limit past 1000"));
    Ok(())
}

#[test]
fn invalid_capability_token_reports_an_error() {
    let mut stack = configured_stack();
    let error = stack
        .exec_checked("'unknown' CAPADD")
        .expect_err("unknown token must fail");
    assert!(error.to_string().contains("invalid token."));
    assert_eq!(stack.capability("shared"), Some("default"));
}
