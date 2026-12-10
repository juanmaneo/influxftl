// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Warp 10-compatible secure-script behavior through the public API.

use std::rc::Rc;

use warpscript::encoding::{hex_decode, opb64_decode, opb64_encode};
use warpscript::secure_script::{
    AES_SCRIPTS_PROPERTY, AES_SECURE_SCRIPTS_PROPERTY, SecureScriptKeyError, WarpSecureCodec,
};
use warpscript::stack::{SecureCodec, SecureScript};
use warpscript::thrift::{SecureScriptPayload, deserialize_secure_script};
use warpscript::{Stack, Value};

const AES_KEY_HEX: &str = "hex:000102030405060708090a0b0c0d0e0f";
const AES_KEY_BASE64: &str = "base64:AAECAwQFBgcICQoLDA0ODw==";
const KNOWN_SECURE_SCRIPT: &str = "5vIf8ji3WokQZJ1p4prg3OXjwgFm.Iwgfzuj5vl7zqmjSV4Q3hkPcF";
const KNOWN_THRIFT_HEX: &str = "1680a0abfef96218076c6f676963616c1805312032202b4200";
const MALFORMED_THRIFT_SCRIPT: &str = "ffbPqiLESYd.OO2OAz8qkF";

#[test]
fn decodes_the_warp_10_interoperability_fixture() -> Result<(), Box<dyn std::error::Error>> {
    let codec = WarpSecureCodec::from_config_value(AES_KEY_HEX)?;
    let expected_payload = SecureScriptPayload {
        timestamp: 1_700_000_000_000,
        key: "logical".to_owned(),
        script: b"1 2 +".to_vec(),
        compressed: false,
    };
    let thrift_bytes = hex_decode(KNOWN_THRIFT_HEX)?;

    assert_eq!(
        deserialize_secure_script(&thrift_bytes)?,
        expected_payload,
        "the fixture should use the documented Compact-Thrift fields"
    );
    assert_eq!(
        codec.unsecure(KNOWN_SECURE_SCRIPT)?,
        SecureScript {
            key: "logical".to_owned(),
            script: "1 2 +".to_owned(),
        },
        "the fixed ciphertext should decrypt with the configured AES key"
    );
    Ok(())
}

#[test]
fn accepts_both_key_encodings_and_round_trips_scripts() -> Result<(), Box<dyn std::error::Error>> {
    let hex_codec = WarpSecureCodec::from_config_value(AES_KEY_HEX)?;
    let base64_codec = WarpSecureCodec::from_config_value(AES_KEY_BASE64)?;
    let script = "'compress me' DROP 1 2 +".repeat(64);
    let secured = hex_codec.secure("logical", &script)?;

    assert_eq!(
        base64_codec.unsecure(&secured)?,
        SecureScript {
            key: "logical".to_owned(),
            script,
        },
        "a script secured with hex-configured AES should decode with the same base64 key"
    );
    Ok(())
}

#[test]
fn compression_is_used_only_when_it_makes_secure_scripts_smaller()
-> Result<(), Box<dyn std::error::Error>> {
    let codec = WarpSecureCodec::from_config_value(AES_KEY_HEX)?;
    let repetitive_script = "0123456789abcdef".repeat(128);
    let alphabet = b"!\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~";
    let mut pseudo_random_script = String::with_capacity(repetitive_script.len());
    let alphabet_length = u32::try_from(alphabet.len())?;
    let mut state = 1_234_567_u32;
    for _position in 0..repetitive_script.len() {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let alphabet_index = usize::try_from(state % alphabet_length)?;
        pseudo_random_script.push(char::from(alphabet[alphabet_index]));
    }
    let repetitive_encoded = codec.secure("logical", &repetitive_script)?;
    let pseudo_random_encoded = codec.secure("logical", &pseudo_random_script)?;

    assert!(
        repetitive_encoded.len() * 10 < pseudo_random_encoded.len(),
        "GZIP should substantially shrink repetitive script data"
    );
    assert_eq!(
        codec.unsecure(&repetitive_encoded)?.script,
        repetitive_script,
        "compressed script data should round-trip"
    );
    assert_eq!(
        codec.unsecure(&pseudo_random_encoded)?.script,
        pseudo_random_script,
        "uncompressed script data should round-trip"
    );
    Ok(())
}

#[test]
fn secure_and_unsecure_check_the_logical_key_and_evalsecure_executes()
-> Result<(), Box<dyn std::error::Error>> {
    let codec = WarpSecureCodec::from_config_value(AES_KEY_HEX)?;
    let mut stack = Stack::new();
    stack.set_secure_codec(Some(Rc::new(codec)));
    stack.exec_checked("'logical' SECUREKEY '1 2 +' SECURE")?;
    let encoded_value = stack.pop()?;
    stack.push(encoded_value.clone());
    stack.exec_checked("UNSECURE")?;
    assert_eq!(
        stack.pop()?,
        Value::string("1 2 +"),
        "UNSECURE should return the original script for the matching logical key"
    );

    stack.exec_checked("'wrong' SECUREKEY")?;
    stack.push(encoded_value);
    let mismatch = stack
        .exec_checked("UNSECURE")
        .expect_err("UNSECURE should reject a different logical key");
    assert!(
        mismatch.to_string().contains("Invalid secure key."),
        "the mismatch should identify the invalid logical key: {mismatch}"
    );

    let mut evaluation_stack = Stack::new();
    evaluation_stack.set_secure_codec(Some(Rc::new(WarpSecureCodec::from_config_value(
        AES_KEY_HEX,
    )?)));
    evaluation_stack.push(Value::string(KNOWN_SECURE_SCRIPT));
    evaluation_stack.exec_checked("EVALSECURE")?;
    assert_eq!(
        evaluation_stack.pop()?,
        Value::Long(3),
        "EVALSECURE should execute the decrypted WarpScript"
    );
    Ok(())
}

#[test]
fn rejects_invalid_key_configuration_wrong_keys_and_corrupt_ciphertext()
-> Result<(), Box<dyn std::error::Error>> {
    assert!(matches!(
        WarpSecureCodec::from_config_value("raw:key"),
        Err(SecureScriptKeyError::UnsupportedEncoding)
    ));
    assert!(matches!(
        WarpSecureCodec::from_config_value("hex:zz"),
        Err(SecureScriptKeyError::Hex(_))
    ));
    assert!(matches!(
        WarpSecureCodec::from_config_value("base64:%%%"),
        Err(SecureScriptKeyError::Base64(_))
    ));
    assert!(matches!(
        WarpSecureCodec::from_config_value("hex:01"),
        Err(SecureScriptKeyError::InvalidKeyLength { length: 1 })
    ));
    assert!(matches!(
        WarpSecureCodec::from_key(&[0_u8; 15]),
        Err(SecureScriptKeyError::InvalidKeyLength { length: 15 })
    ));

    let codec = WarpSecureCodec::from_config_value(AES_KEY_HEX)?;
    let wrong_key_codec = WarpSecureCodec::from_key(&[0_u8; 16])?;
    assert!(
        wrong_key_codec.unsecure(KNOWN_SECURE_SCRIPT).is_err(),
        "ciphertext should not decrypt with a different AES wrapping key"
    );
    assert!(
        codec.unsecure("not valid OPB64!").is_err(),
        "invalid OPB64 characters should be rejected"
    );

    let mut ciphertext = opb64_decode(KNOWN_SECURE_SCRIPT)?;
    let first_byte = ciphertext
        .first_mut()
        .expect("the interoperability ciphertext should not be empty");
    *first_byte ^= 1;
    let modified_ciphertext = opb64_encode(&ciphertext);
    assert!(
        codec.unsecure(&modified_ciphertext).is_err(),
        "modified ciphertext should fail the AES integrity check"
    );
    Ok(())
}

#[test]
fn rejects_malformed_compact_thrift_payloads() {
    let codec =
        WarpSecureCodec::from_config_value(AES_KEY_HEX).expect("the fixed AES key should be valid");
    assert!(
        codec.unsecure(MALFORMED_THRIFT_SCRIPT).is_err(),
        "valid AES wrapping around a truncated Compact-Thrift payload should be rejected"
    );
    assert!(
        deserialize_secure_script(&[0x16]).is_err(),
        "a truncated Compact-Thrift field should be rejected"
    );
}

#[test]
fn secure_script_configuration_property_name_is_stable() {
    assert_eq!(
        AES_SCRIPTS_PROPERTY, "warp.aes.scripts",
        "the canonical property should match Warp 10"
    );
    assert_eq!(
        AES_SECURE_SCRIPTS_PROPERTY, "warp.aes.securescripts",
        "the existing public constant should retain the legacy property name"
    );
}
