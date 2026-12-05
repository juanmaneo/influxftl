// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public API tests for the Windows-1252 charset.

use warpscript::{Stack, Value};

// Canonical name and aliases confirmed against the Warp 10 oracle.
const NAMES: [&str; 3] = ["Windows-1252", "cP1252", "CP5348"];

#[test]
fn encodes_windows_1252() -> warpscript::Result<()> {
    for name in NAMES {
        let mut stack = Stack::new();
        stack.exec(&format!("'Aé€Ÿ漢😀\u{81}�' '{name}' ->BYTES"))?;
        assert_eq!(stack.pop()?, Value::bytes(b"A\xe9\x80\x9f????"));
    }
    Ok(())
}

#[test]
fn decodes_windows_1252() -> warpscript::Result<()> {
    for name in NAMES {
        let mut stack = Stack::new();
        stack.exec(&format!(
            "'41808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9fe9' HEX-> '{name}' BYTES->"
        ))?;
        assert_eq!(
            stack.pop()?,
            Value::string("A€�‚ƒ„…†‡ˆ‰Š‹Œ�Ž��‘’“”•–—˜™š›œ�žŸé")
        );
    }
    Ok(())
}

#[test]
fn rejects_non_jdk_alias() {
    for script in ["'a' 'x-cp1252' ->BYTES", "'61' HEX-> 'x-cp1252' BYTES->"] {
        let err = Stack::new().exec(script).expect_err("unsupported alias");
        assert!(err.to_string().contains("unsupported encoding 'x-cp1252'"));
    }
}
