// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Public-API coverage for legacy OpenPGP packets and SHA3-256.

use warpscript::{Stack, Value};

const KEY_ID: &str = "06B3F580C1B8E3C5";
const PUBLIC_RING_HEX: &str = concat!(
    "c68f035f5e10000000010400bb405da271264488ab60a67db9e18bb2c5c7ee6eb63c59564ef3",
    "2430e9280d7c2c696fe2acc0391164861b886b97ed873f576193fe5297054c295b0cc473f098",
    "252cf1cd85a426efd2c60246c9d4aa1b7b2aa46983cbcd322cc4007c82897081c809044d3096",
    "672f902fedda36172b43b69b15a623067d9c06b3f580c1b8e3c50011010001",
);
const SECRET_RING_HEX: &str = concat!(
    "c5c11a035f5e10000000010400bb405da271264488ab60a67db9e18bb2c5c7ee6eb63c59564e",
    "f32430e9280d7c2c696fe2acc0391164861b886b97ed873f576193fe5297054c295b0cc473f0",
    "98252cf1cd85a426efd2c60246c9d4aa1b7b2aa46983cbcd322cc4007c82897081c809044d30",
    "96672f902fedda36172b43b69b15a623067d9c06b3f580c1b8e3c500110100010004009cb0e2",
    "e9c0d76df813b8dff94b67a297e98b414961b3a46a65cc6e978333e1fcebc91b384aa8dbd863",
    "0f19d1117fe3e30e2d17d958b351eebbe9cb6826a88245cfb6888538a8b7b196b3732ee292e2",
    "1e792f830555312a68003341bfbc2f361f63df596faa9d2f86b7f50d0aacb8954dae9c0c5965",
    "3a4eb99bac10aef15e652d0200e726619e8b1bd0312c1f820720d0306ae7e9431babdcb485e6",
    "00165f39f1638ecbd32256fe554c19a12ea0562ea2cf4ff87b98b84ea0034b2fbbd3f8a4aa93",
    "7b0200cf61d3b53643ddcb5c36b14ee70af5eff3a7b8a3a08805f40dd65bb148bac520e8ce80",
    "b78e3e504c0fdc1e0043f4aefa0586cf8390504ba525b87b0830b621bf0200d0003229f19423",
    "b0b64e98d4ae611392d05f72df4da90b87a8feb7a9a4f7bc70bd1ed6d54765f0f462714aa8a5",
    "191a10aed5e14f23a6760533fcb866362f57d5a265",
);
const V3_SIGNATURE_HEX: &str = concat!(
    "c2950305005f5e100106b3f580c1b8e3c5010cc93804008b01754a7f3f2f7d26c3b2bf3006b0",
    "a3407de8a2dde16971670d9d6cc5f497f2ce92b7d03591e30d42b8fdb3497886ede9aa9f1dab",
    "3bb714ceb94ed281e985f1f40b8281d89251509ecfafd6c76056e95683eab7b0537d4f9bcdc2",
    "379feb7904f434914f0adce4f4d58e65809ef5346051e49afeaca3d6d8c54e80b6bf5b8931",
);
const SED_MESSAGE_HEX: &str = concat!(
    "c18c0306b3f580c1b8e3c50103fe2b00f3f273ca606a6f5bc7faa06f81468d2832ba303f76ac",
    "9c0e0f7130b4d852cdf3148b6eca9c06f3c02b9d7759c226e144ac7e324aae0968f9e2c0ff0e",
    "9584ad2259bcbfd82ce02339032a9df4c87137622973230e0195b4cfa0199d184678dc50033c",
    "f9f9b5010ff27b524a206528321ccd250a6073ed4b8d5b28d482cb10c9278f1436564d1e97d1",
    "2a0382605a388fc33d97741a7ed6fb6fb6bcdbfa778853c7eec7b65d1fb42b",
);

#[test]
fn parses_v3_key_and_signs_with_sha3_256() -> warpscript::Result<()> {
    let mut info_stack = Stack::new();
    info_stack.exec(&format!(
        "'{PUBLIC_RING_HEX}' HEX-> PGPRING 0 GET PGPINFO '{KEY_ID}' GET 'algorithm' GET"
    ))?;
    assert_eq!(
        info_stack.pop()?,
        Value::string("RSA_GENERAL"),
        "a v3 RSA key should be available through PGPINFO"
    );

    let mut sign_stack = Stack::new();
    sign_stack.exec(&format!(
        "'hello' DUP {{ 'passphrase' '' 'keyring' '{SECRET_RING_HEX}' HEX-> PGPRING 0 GET 'keyid' '{KEY_ID}' 'digest' 'SHA3-256' 'armor' false }} PGPSIGN '{PUBLIC_RING_HEX}' HEX-> PGPRING 0 GET '{KEY_ID}' true PGPVERIFY"
    ))?;
    assert_eq!(
        sign_stack.pop()?,
        Value::Boolean(true),
        "a SHA3-256 signature made with a v3 RSA secret key should verify"
    );
    Ok(())
}

#[test]
fn verifies_v3_sha3_256_signature() -> warpscript::Result<()> {
    let mut stack = Stack::new();
    stack.exec(&format!(
        "'hello' '{V3_SIGNATURE_HEX}' HEX-> '{PUBLIC_RING_HEX}' HEX-> PGPRING 0 GET '{KEY_ID}' true PGPVERIFY"
    ))?;
    assert_eq!(
        stack.pop()?,
        Value::Boolean(true),
        "a valid v3 SHA3-256 signature should verify"
    );
    Ok(())
}

#[test]
fn decrypts_legacy_sed_message_with_v3_key() -> warpscript::Result<()> {
    let mut stack = Stack::new();
    stack.exec(&format!(
        "'{SED_MESSAGE_HEX}' HEX-> '{SECRET_RING_HEX}' HEX-> PGPRING 0 GET '{KEY_ID}' '' PGPDECRYPT"
    ))?;
    assert_eq!(
        stack.pop()?,
        Value::bytes(b"hello"),
        "a legacy SED packet encrypted to a v3 RSA key should decrypt"
    );
    Ok(())
}
