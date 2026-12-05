// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! UTF-32 behavior observed against the Warp 10 oracle.

use warpscript::{Stack, Value};

#[test]
fn encodes_oracle_aliases() -> warpscript::Result<()> {
    for (names, expected) in [
        (
            &[
                "UTF-32",
                "UTF_32",
                "utf32",
                "UTF-32BE",
                "UTF_32BE",
                "X-UTF-32BE",
            ][..],
            "000000410001f600",
        ),
        (
            &["UTF-32LE", "UTF_32LE", "X-UTF-32LE"][..],
            "4100000000f60100",
        ),
        (
            &["X-UTF-32BE-BOM", "UTF-32BE-BOM", "UTF_32BE_BOM"][..],
            "0000feff000000410001f600",
        ),
        (
            &["X-UTF-32LE-BOM", "UTF-32LE-BOM", "UTF_32LE_BOM"][..],
            "fffe00004100000000f60100",
        ),
    ] {
        for name in names {
            let mut stack = Stack::new();
            stack.exec(&format!("'A😀' '{name}' ->BYTES ->HEX"))?;
            assert_eq!(stack.pop()?, Value::string(expected), "encoding {name}");
            stack.exec(&format!("'' '{name}' ->BYTES ->HEX"))?;
            assert_eq!(stack.pop()?, Value::string(""), "empty encoding {name}");
        }
    }
    Ok(())
}

#[test]
fn decodes_bom_and_malformed_sequences() -> warpscript::Result<()> {
    for (name, input, expected) in [
        ("UTF-32", "fffe000041000000", "A"),
        ("UTF-32", "0000feff00000041", "A"),
        ("UTF-32BE", "0000feff0000feff", "\u{feff}"),
        ("UTF-32LE", "fffe000041000000", "A"),
        ("X-UTF-32BE-BOM", "00000041", "A"),
        ("X-UTF-32LE-BOM", "41000000", "A"),
        ("UTF-32BE", "fffe000000000041", "�A"),
        ("UTF-32BE", "00110000000000410001", "�A�"),
        ("UTF-32", "0000d80000000041", "�A"),
        ("UTF-32", "0000d83d0000de00", "😀"),
        ("UTF-32BE", "0000004100", "A�"),
        ("UTF-32BE", "000000410000", "A�"),
        ("UTF-32BE", "00000041000000", "A�"),
        ("UTF-32LE", "00000041", "�"),
        ("UTF-32", "", ""),
    ] {
        let mut stack = Stack::new();
        stack.exec(&format!("'{input}' HEX-> '{name}' BYTES->"))?;
        assert_eq!(
            stack.pop()?,
            Value::string(expected),
            "decoding {name} {input}"
        );
    }
    Ok(())
}

#[test]
fn rejects_unrecognized_aliases() {
    for name in ["UTF32BE", "UTF32LE", "X-UTF-32", "UTF32BE-BOM"] {
        for script in [
            format!("'A' '{name}' ->BYTES"),
            format!("'41' HEX-> '{name}' BYTES->"),
        ] {
            let error = Stack::new()
                .exec(&script)
                .expect_err("unsupported alias should fail");
            assert!(
                error.to_string().contains("unsupported encoding"),
                "{script}: {error}"
            );
        }
    }
}
