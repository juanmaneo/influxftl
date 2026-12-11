// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! The public scalar parser used by HTTP ingress must not decode extended values first.

use warpscript::encoder::EncodedValue;
use warpscript::error::fault::NumberFormatError;
use warpscript::valueparse::{ValueMode, parse_value, parse_value_with_mode};
use warpscript::{Error, Value};

#[test]
fn scalar_mode_preserves_supported_values_and_quoted_extended_syntax() {
    for (text, expected) in [
        ("42", Value::Long(42)),
        ("1.25", Value::Double(1.25)),
        ("1e3", Value::Double(1000.0)),
        ("T", Value::Boolean(true)),
        ("false", Value::Boolean(false)),
        ("'HH:NaN:2'", Value::from("HH:NaN:2")),
        ("'hex:ff'", Value::from("hex:ff")),
        ("'b64:YQ=='", Value::from("b64:YQ==")),
        ("'[ [ 1 ] ]'", Value::from("[ [ 1 ] ]")),
        ("'cpu}x%20%C3%A9'", Value::from("cpu}x é")),
    ] {
        let parsed = parse_value_with_mode(text, ValueMode::Scalar)
            .expect("supported scalar syntax must parse without extended conversion");
        assert_eq!(
            parsed.to_value(),
            expected,
            "scalar mode must preserve the value of {text}"
        );
        assert!(
            !matches!(parsed, EncodedValue::Bytes(_) | EncodedValue::Null),
            "scalar parsing must not produce binary or delete-marker values"
        );
    }
}

#[test]
fn scalar_mode_refuses_extended_and_null_like_values_with_numeric_causes() {
    for text in [
        "HH:1:2",
        "HH:NaN:2",
        "HH:Infinity:2",
        "HH:-Infinity:2",
        "Q:1:0:0:0",
        "hex:ff",
        "hex:",
        "b64:YQ==",
        "b64:",
        "[ ]",
        "[! ]",
        "[ [ 1 ] ]",
        "null",
        "NULL",
    ] {
        let failure = parse_value_with_mode(text, ValueMode::Scalar)
            .expect_err("unsupported scalar syntax must fail before extended decoding");
        assert_eq!(failure.offset, 0, "the scalar value starts at offset zero");
        assert_eq!(
            failure.cause,
            Some(Error::NumberFormat(NumberFormatError::InvalidInput(
                text.to_owned()
            ))),
            "{text} must retain its numeric parse cause, not an extended decoder's result"
        );
    }
}

#[test]
fn default_and_explicit_extended_modes_retain_extended_value_support() {
    for (text, expected) in [
        (
            "HH:1:2",
            EncodedValue::Long(warpscript::geoxp::to_geoxp_point(1.0, 2.0)),
        ),
        ("Q:1:0:0:0", EncodedValue::Long(-140_739_635_871_745)),
        ("hex:ff", EncodedValue::Bytes(vec![255].into())),
        ("b64:YQ==", EncodedValue::Bytes(vec![b'a'].into())),
        ("[ ]", EncodedValue::Bytes(vec![0x78, 0, 0].into())),
    ] {
        assert_eq!(
            parse_value(text).expect("the default evaluator parser must retain extended syntax"),
            expected,
            "the default parser must still interpret {text} as an extended value"
        );
        assert_eq!(
            parse_value_with_mode(text, ValueMode::Extended)
                .expect("explicit extended mode must retain extended syntax"),
            expected,
            "explicit extended mode must agree with the default parser for {text}"
        );
    }
}
