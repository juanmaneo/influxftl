// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Quasar capability validation through the production host execution API.

use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use influxftl::exec::{execute_with_config, execute_with_config_and_capability_tokens};
use influxftl::host::{CAPABILITIES_VARIABLE, CAPADD_TOKENS_VARIABLE, CONFIG_VARIABLE};
use influxftl::{HostConfig, HostConfigError};
use warpscript::datastore::MemoryDatastore;
use warpscript::encoding::hex_encode;
use warpscript::quasar::{QuasarCodec, ReadToken, StringMap, WriteToken};

type TestResult = Result<(), Box<dyn Error>>;
type Properties = BTreeMap<String, String>;

// Public deterministic test vectors, not deployment credentials.
const AES: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
const SIP: [u8; 16] = [16; 16];
const APP: [u8; 16] = [32; 16];
const TRL_NAME: &str = "host.full.1-0123456789abcdef0123456789abcdef.trl";
const UNSUPPORTED_TOKEN_ATTRIBUTE_PROPERTIES: [&str; 3] = [
    "warp.token.banned.attributes",
    "warp.token.read.attributes.default",
    "warp.token.write.attributes.default",
];

fn properties() -> Properties {
    [
        ("warp.aes.token".into(), format!("hex:{}", hex_encode(&AES))),
        (
            "warp.hash.token".into(),
            format!("hex:{}", hex_encode(&SIP)),
        ),
        ("warp.hash.app".into(), format!("hex:{}", hex_encode(&APP))),
    ]
    .into_iter()
    .collect()
}

fn host(settings: &Properties, legacy: Option<&str>) -> Result<HostConfig, Box<dyn Error>> {
    let json = serde_json::to_string(settings)?;
    Ok(HostConfig::from_lookup(&|name| match name {
        CONFIG_VARIABLE => Some(OsString::from(&json)),
        CAPADD_TOKENS_VARIABLE => legacy.map(OsString::from),
        CAPABILITIES_VARIABLE => Some(OsString::from(r#"{"shared":"default"}"#)),
        _ => None,
    })?)
}

fn attributes() -> StringMap {
    [
        (".cap:shared".into(), "token".into()),
        (".cap:limits".into(), "42".into()),
        ("ordinary".into(), "not-a-capability".into()),
    ]
    .into_iter()
    .collect()
}

fn read_record() -> ReadToken {
    ReadToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,
        lookup: None,
        groovy: None,
        max_fetch_size: None,
        app_name: Some("issuer".into()),
        apps: vec![],
        owners: vec![],
        producers: vec![],
        billed_id: vec![],
        hooks: None,
        attributes: Some(attributes()),
        labels: None,
        dataviz: None,
    }
}

fn write_record() -> WriteToken {
    WriteToken {
        issuance_timestamp: 1,
        expiry_timestamp: i64::MAX,
        lookup: None,
        producer_id: vec![0; 16],
        owner_id: vec![1; 16],
        app_name: "issuer".into(),
        indices: Some(vec![1, 2]),
        labels: None,
        attributes: Some(attributes()),
    }
}

fn scratch_dir(label: &str) -> Result<PathBuf, Box<dyn Error>> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let directory = std::env::temp_dir().join(format!(
        "influxftl-host-quasar-{label}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir(&directory)?;
    Ok(directory)
}

#[test]
fn read_and_write_capabilities_reach_script_and_request_stacks() -> TestResult {
    let configured = host(&properties(), None)?;
    let codec = QuasarCodec::new(&AES, &SIP)?;
    for token in [
        codec.encode_read(&read_record())?,
        codec.encode_write(&write_record())?,
    ] {
        let script =
            format!("'{token}' CAPADD 'shared' CAPGET 'limits' CAPGET 'ordinary' CAPCHECK");
        let scripted = execute_with_config(&script, None, &configured)?;
        assert_eq!(
            scripted.json, r#"[false,"42","token"]"#,
            "CAPADD must grant only capability attributes"
        );
        let requested = execute_with_config_and_capability_tokens(
            "'shared' CAPGET 'limits' CAPGET 'ordinary' CAPCHECK",
            None,
            &configured,
            &[&token],
        )?;
        assert_eq!(
            requested.json, scripted.json,
            "request tokens must use the same validator"
        );
        let fresh = execute_with_config("'limits' CAPCHECK", None, &configured)?;
        assert_eq!(
            fresh.json, "[false]",
            "token grants must not leak to later stacks"
        );
    }
    Ok(())
}

#[test]
fn valid_tokens_without_attributes_are_accepted_without_grants() -> TestResult {
    let configured = host(&properties(), None)?;
    let codec = QuasarCodec::new(&AES, &SIP)?;
    let mut read = read_record();
    read.attributes = None;
    let mut write = write_record();
    write.attributes = None;
    for token in [codec.encode_read(&read)?, codec.encode_write(&write)?] {
        let result = execute_with_config_and_capability_tokens(
            "'limits' CAPCHECK",
            None,
            &configured,
            &[&token],
        )?;
        assert_eq!(
            result.json, "[false]",
            "a valid attribute-free token must be a no-op"
        );
    }
    Ok(())
}

#[test]
fn invalid_tokens_are_rejected_without_disclosing_decoding_details() -> TestResult {
    let configured = host(&properties(), None)?;
    let codec = QuasarCodec::new(&AES, &SIP)?;
    let mut expired_read = read_record();
    expired_read.expiry_timestamp = 0;
    let mut expired_write = write_record();
    expired_write.expiry_timestamp = 0;
    let wrong_hash = QuasarCodec::new(&AES, &[99; 16])?;
    let wrong_aes = QuasarCodec::new(&[99; 16], &SIP)?;
    let valid = codec.encode_read(&read_record())?;
    let mut tampered = valid.clone().into_bytes();
    tampered[0] = if tampered[0] == b'.' { b'0' } else { b'.' };
    let tokens = [
        String::new(),
        "not a token!".into(),
        String::from_utf8(tampered)?,
        codec.encode_read(&expired_read)?,
        codec.encode_write(&expired_write)?,
        wrong_hash.encode_read(&read_record())?,
        wrong_aes.encode_write(&write_record())?,
    ];
    for token in tokens {
        let requested =
            execute_with_config_and_capability_tokens("1", None, &configured, &[&token])
                .expect_err("an invalid request token must prevent execution");
        assert_eq!(requested.ops, 0, "validation must precede the script");
        assert_eq!(
            requested.message, "invalid token.",
            "clients must not see cryptographic details"
        );
        let scripted = execute_with_config(&format!("'{token}' CAPADD"), None, &configured)
            .expect_err("CAPADD must reject the same invalid token");
        assert!(
            scripted.message.contains("invalid token."),
            "CAPADD must report a generic rejection"
        );
    }
    let disabled =
        execute_with_config_and_capability_tokens("1", None, &HostConfig::default(), &[&valid])
            .expect_err("unconfigured keys must not enable Quasar validation");
    assert_eq!(
        disabled.ops, 0,
        "unconfigured tokens must be denied before execution"
    );
    Ok(())
}

#[test]
fn explicit_legacy_entries_override_quasar_even_for_revoked_tokens() -> TestResult {
    let directory = scratch_dir("legacy")?;
    std::fs::write(directory.join(TRL_NAME), "+issuer\n")?;
    let mut settings = properties();
    settings.insert(
        "warp.trl.dir".into(),
        directory.to_string_lossy().into_owned(),
    );
    let codec = QuasarCodec::new(&AES, &SIP)?;
    let token = codec.encode_read(&read_record())?;
    let legacy = serde_json::to_string(&BTreeMap::from([
        (token.as_str(), BTreeMap::from([(".cap:limits", "legacy")])),
        ("literal", BTreeMap::from([(".cap:limits", "literal")])),
        ("empty", BTreeMap::new()),
    ]))?;
    let configured = host(&settings, Some(&legacy))?;
    for (credential, expected) in [
        (&*token, r#"["legacy"]"#),
        ("literal", r#"["literal"]"#),
        ("empty", "[null]"),
    ] {
        let result = execute_with_config_and_capability_tokens(
            "'limits' CAPGET",
            None,
            &configured,
            &[credential],
        )?;
        assert_eq!(
            result.json, expected,
            "explicit legacy entries must remain exact overrides"
        );
    }
    let unknown =
        execute_with_config_and_capability_tokens("1", None, &configured, &["literal-suffix"])
            .expect_err("legacy entries must match exactly");
    assert_eq!(unknown.ops, 0, "an unknown token must prevent execution");
    Ok(())
}

#[test]
fn trl_snapshots_reject_token_hashes_and_application_names() -> TestResult {
    let codec = QuasarCodec::new(&AES, &SIP)?;
    for token in [
        codec.encode_read(&read_record())?,
        codec.encode_write(&write_record())?,
    ] {
        for contents in [
            format!("{:016x}\n", codec.token_revocation_hash(&token)),
            "+issuer\n".into(),
        ] {
            let directory = scratch_dir("revoked")?;
            std::fs::write(directory.join(TRL_NAME), contents)?;
            let mut settings = properties();
            settings.insert(
                "warp.trl.dir".into(),
                directory.to_string_lossy().into_owned(),
            );
            settings.insert("warp.trl.startup.delay".into(), "0".into());
            let configured = host(&settings, None)?;
            let rejected =
                execute_with_config_and_capability_tokens("1", None, &configured, &[&token])
                    .expect_err("the loaded TRL must reject revoked tokens and issuers");
            assert_eq!(
                rejected.ops, 0,
                "revoked credentials must prevent execution"
            );
        }
    }
    Ok(())
}

#[test]
fn trl_is_a_startup_snapshot_and_uses_the_newest_file_per_group() -> TestResult {
    let directory = scratch_dir("snapshot")?;
    std::fs::write(directory.join(TRL_NAME), "+issuer\n")?;
    let newest = directory.join("host.full.2-0123456789abcdef0123456789abcdef.trl");
    std::fs::write(&newest, "# empty current list\n")?;
    let mut settings = properties();
    settings.insert(
        "warp.trl.dir".into(),
        directory.to_string_lossy().into_owned(),
    );
    let configured = host(&settings, None)?;
    let codec = QuasarCodec::new(&AES, &SIP)?;
    let token = codec.encode_write(&write_record())?;
    std::fs::write(newest, "+issuer\n")?;
    let accepted =
        execute_with_config_and_capability_tokens("'limits' CAPGET", None, &configured, &[&token])?;
    assert_eq!(
        accepted.json, r#"["42"]"#,
        "file changes must not mutate an installed snapshot"
    );
    let reloaded = host(&settings, None)?;
    execute_with_config_and_capability_tokens("1", None, &reloaded, &[&token])
        .expect_err("reconstructing HostConfig must load the changed revocation snapshot");
    Ok(())
}

#[test]
fn selected_keys_are_required_validated_and_redacted() -> TestResult {
    for property in ["warp.hash.token", "warp.aes.token", "warp.hash.app"] {
        let mut missing = properties();
        missing.remove(property);
        let missing_error =
            host(&missing, None).expect_err("partial Quasar configuration must fail startup");
        assert!(
            missing_error.to_string().contains(property),
            "the missing property must be identified"
        );
        for value in [
            "raw:private-marker",
            "hex:zz",
            "hex:0",
            "base64:!",
            "hex:00",
        ] {
            let mut invalid = properties();
            invalid.insert(property.into(), value.into());
            let error = host(&invalid, Some(r#"{"literal":{}}"#))
                .expect_err("a legacy map must not hide an invalid selected key");
            let report = format!("{error:?}: {error}");
            assert!(
                report.contains(property),
                "invalid key errors must identify the property"
            );
            assert!(
                !report.contains(value),
                "key material must not appear in errors"
            );
        }
    }
    let configured = host(&properties(), None)?;
    let debug = format!("{configured:?}");
    assert!(
        !debug.contains(&hex_encode(&AES)),
        "HostConfig Debug must redact key material"
    );
    assert!(
        !debug.contains(&hex_encode(&APP)),
        "HostConfig Debug must redact application keys"
    );
    Ok(())
}

#[test]
fn malformed_key_encodings_preserve_typed_causes() -> TestResult {
    for value in ["hex:zz", "base64:!"] {
        let mut settings = properties();
        settings.insert("warp.hash.token".into(), value.into());
        let json = serde_json::to_string(&settings)?;
        let error: HostConfigError = HostConfig::from_lookup(&|name| {
            (name == CONFIG_VARIABLE).then(|| OsString::from(&json))
        })
        .expect_err("malformed encoded keys must fail construction");
        assert!(
            error.source().is_some(),
            "key decode errors must retain their typed cause"
        );
    }
    Ok(())
}

#[test]
fn base64_and_all_reference_aes_lengths_are_supported() -> TestResult {
    let codec = QuasarCodec::new(&AES, &SIP)?;
    let token = codec.encode_read(&read_record())?;
    let mut base64 = properties();
    base64.insert(
        "warp.aes.token".into(),
        "base64:AAECAwQFBgcICQoLDA0ODw==".into(),
    );
    base64.insert(
        "warp.hash.token".into(),
        "base64:EBAQEBAQEBAQEBAQEBAQEA==".into(),
    );
    base64.insert(
        "warp.hash.app".into(),
        "base64:ICAgICAgICAgICAgICAgIA==".into(),
    );
    let configured = host(&base64, None)?;
    execute_with_config_and_capability_tokens("1", None, &configured, &[&token])?;
    for length in [24, 32] {
        let key = vec![7; length];
        let mut settings = properties();
        settings.insert("warp.aes.token".into(), format!("hex:{}", hex_encode(&key)));
        let longer_codec = QuasarCodec::new(&key, &SIP)?;
        let longer_token = longer_codec.encode_write(&write_record())?;
        let longer_host = host(&settings, None)?;
        let accepted = execute_with_config_and_capability_tokens(
            "'limits' CAPGET",
            None,
            &longer_host,
            &[&longer_token],
        )?;
        assert_eq!(
            accepted.json, r#"["42"]"#,
            "reference AES key lengths must work"
        );
    }
    Ok(())
}

#[test]
fn unsupported_token_attribute_settings_fail_closed() -> TestResult {
    for property in UNSUPPORTED_TOKEN_ATTRIBUTE_PROPERTIES {
        for value in ["", ".cap:private-policy-marker"] {
            for legacy in [None, Some(r#"{"literal":{}}"#)] {
                for mut settings in [Properties::new(), properties()] {
                    settings.insert(property.into(), value.into());
                    let json = serde_json::to_string(&settings)?;
                    let error: HostConfigError = HostConfig::from_lookup(&|name| match name {
                        CONFIG_VARIABLE => Some(OsString::from(&json)),
                        CAPADD_TOKENS_VARIABLE => legacy.map(OsString::from),
                        _ => None,
                    })
                    .expect_err("selected token attribute policies must fail with or without Quasar keys or legacy entries, even when empty");
                    assert!(
                        matches!(
                            &error,
                            HostConfigError::UnsupportedTokenAttributeSetting {
                                property: rejected_property,
                            } if *rejected_property == property
                        ),
                        "unsupported token attribute policies must return their property-specific typed error"
                    );
                    let report = format!("{error:?}: {error}");
                    assert!(
                        report.contains(property),
                        "the unsupported token attribute property must be identified"
                    );
                    assert!(
                        !report.contains("private-policy-marker"),
                        "token attribute policy values must not appear in errors"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn unsupported_token_attribute_settings_stop_the_binary_before_execution() -> TestResult {
    for property in UNSUPPORTED_TOKEN_ATTRIBUTE_PROPERTIES {
        let settings = Properties::from([(property.into(), ".cap:private-policy-marker".into())]);
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_influxftl"))
            .env_remove(CAPABILITIES_VARIABLE)
            .env(CAPADD_TOKENS_VARIABLE, r#"{"literal":{}}"#)
            .env_remove("INFLUXFTL_METASETS_KEY")
            .env_remove("INFLUXFTL_HTTP_BEARER_TOKEN")
            .env_remove("INFLUXFTL_DATASTORE")
            .env(CONFIG_VARIABLE, serde_json::to_string(&settings)?)
            .args(["eval", "1"])
            .output()?;
        assert!(
            !output.status.success(),
            "unsupported token attribute policies must fail process startup without Quasar keys"
        );
        assert!(
            output.stdout.is_empty(),
            "the script must not execute after token attribute policy rejection"
        );
        let stderr = String::from_utf8(output.stderr)?;
        assert!(
            stderr.contains(property),
            "startup must identify the unsupported token attribute property"
        );
        assert!(
            !stderr.contains("private-policy-marker"),
            "startup must not disclose token attribute policy values"
        );
    }
    Ok(())
}

#[test]
fn unsupported_trl_scheduling_fails_instead_of_being_ignored() -> TestResult {
    for (property, value) in [
        ("warp.trl.scan.period", "60000"),
        ("warp.trl.startup.delay", "1"),
        ("warp.trl.startup.delay", "-1"),
        ("warp.trl.startup.delay", "invalid"),
    ] {
        let mut settings = properties();
        settings.insert(property.into(), value.into());
        let error =
            host(&settings, None).expect_err("unsupported scheduling must not be silently ignored");
        assert!(
            error.to_string().contains(property),
            "the unsupported property must be identified"
        );
    }
    let mut mandatory = properties();
    mandatory.insert("warp.trl.startup.delay".into(), "0".into());
    let missing = host(&mandatory, None).expect_err("mandatory TRL loading requires a directory");
    assert!(
        missing.to_string().contains("warp.trl.dir"),
        "the missing TRL directory must be identified"
    );
    Ok(())
}

#[test]
fn invalid_trl_snapshots_fail_startup_with_causes() -> TestResult {
    let empty = scratch_dir("empty")?;
    let malformed = scratch_dir("malformed")?;
    std::fs::write(malformed.join(TRL_NAME), "not-a-hash\n")?;
    for directory in [empty.join("missing"), empty, malformed] {
        let mut settings = properties();
        settings.insert(
            "warp.trl.dir".into(),
            directory.to_string_lossy().into_owned(),
        );
        let error = host(&settings, None).expect_err("a configured unusable TRL must fail startup");
        assert!(
            error.source().is_some(),
            "TRL failures must preserve their cause"
        );
    }
    Ok(())
}

#[test]
fn key_validation_errors_keep_their_types_and_sources() -> TestResult {
    for property in ["warp.hash.token", "warp.hash.app"] {
        for length in [0, 15, 17] {
            let mut settings = properties();
            settings.insert(
                property.into(),
                format!("hex:{}", hex_encode(&vec![0; length])),
            );
            let error =
                host(&settings, None).expect_err("SipHash keys must contain exactly 16 bytes");
            assert!(
                matches!(error.downcast_ref::<HostConfigError>(), Some(HostConfigError::InvalidQuasarHashKeyLength { property: failed, .. }) if *failed == property),
                "hash-key length failures must retain their typed conversion cause"
            );
            assert!(
                error
                    .source()
                    .and_then(|cause| cause.downcast_ref::<std::array::TryFromSliceError>())
                    .is_some(),
                "the conversion cause must remain inspectable"
            );
        }
    }
    let mut wrong_aes = properties();
    wrong_aes.insert("warp.aes.token".into(), "hex:00".into());
    let aes_error =
        host(&wrong_aes, None).expect_err("an invalid AES key length must fail startup");
    assert!(
        matches!(
            aes_error.downcast_ref::<HostConfigError>(),
            Some(HostConfigError::InvalidQuasarAesKey(
                warpscript::quasar::QuasarError::InvalidAesKeyLength(1)
            ))
        ),
        "AES-key failures must preserve the codec's typed error"
    );
    let mut malformed = properties();
    malformed.insert("warp.hash.token".into(), "base64:!".into());
    let encoding_error = host(&malformed, None).expect_err("malformed key text must fail startup");
    assert!(
        matches!(
            encoding_error.downcast_ref::<HostConfigError>(),
            Some(HostConfigError::InvalidQuasarKeyEncoding {
                property: "warp.hash.token",
                ..
            })
        ),
        "encoding failures must retain the selected property's context"
    );
    let mut unsupported = properties();
    unsupported.insert(
        "warp.hash.token".into(),
        "base64:data:ignored,EBAQEBAQEBAQEBAQEBAQEA==".into(),
    );
    let uri_error =
        host(&unsupported, None).expect_err("data URIs are not key configuration values");
    assert!(
        matches!(
            uri_error.downcast_ref::<HostConfigError>(),
            Some(HostConfigError::UnsupportedQuasarKeyEncoding {
                property: "warp.hash.token"
            })
        ),
        "unsupported key encodings must have a typed rejection"
    );
    let trl_only = BTreeMap::from([("warp.trl.dir".into(), "unused".into())]);
    let missing_error =
        host(&trl_only, None).expect_err("TRL-only configuration must require Quasar keys");
    assert!(
        matches!(
            missing_error.downcast_ref::<HostConfigError>(),
            Some(HostConfigError::MissingQuasarProperty {
                property: "warp.hash.token"
            })
        ),
        "a missing selected key must be a typed configuration error"
    );
    Ok(())
}

#[test]
fn trl_io_errors_retain_the_original_io_cause() -> TestResult {
    let directory = scratch_dir("io-cause")?;
    let mut settings = properties();
    settings.insert(
        "warp.trl.dir".into(),
        directory.join("missing").to_string_lossy().into_owned(),
    );
    let error =
        host(&settings, None).expect_err("an unreadable configured directory must fail startup");
    let host_error = error
        .downcast_ref::<HostConfigError>()
        .expect("startup must return HostConfigError");
    let HostConfigError::InvalidQuasarTrl(warpscript::quasar::TrlError::Io { source, .. }) =
        host_error
    else {
        panic!("the TRL failure must retain its typed I/O cause");
    };
    assert_eq!(
        source.kind(),
        std::io::ErrorKind::NotFound,
        "callers must be able to inspect the original I/O error kind"
    );
    assert!(
        source.raw_os_error().is_some(),
        "the original operating-system error code must be preserved"
    );
    Ok(())
}

#[test]
fn malformed_selected_keys_stop_the_binary_before_execution() -> TestResult {
    let mut settings = properties();
    settings.insert("warp.aes.token".into(), "raw:private-marker".into());
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_influxftl"))
        .env_remove(CAPABILITIES_VARIABLE)
        .env_remove(CAPADD_TOKENS_VARIABLE)
        .env_remove("INFLUXFTL_METASETS_KEY")
        .env_remove("INFLUXFTL_HTTP_BEARER_TOKEN")
        .env_remove("INFLUXFTL_DATASTORE")
        .env(CONFIG_VARIABLE, serde_json::to_string(&settings)?)
        .args(["eval", "1"])
        .output()?;
    assert!(
        !output.status.success(),
        "invalid selected keys must fail process startup"
    );
    assert!(
        output.stdout.is_empty(),
        "the script must not execute after key validation fails"
    );
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("warp.aes.token"),
        "startup must identify the invalid property"
    );
    assert!(
        !stderr.contains("private-marker"),
        "startup must not disclose selected key values"
    );
    Ok(())
}

#[test]
fn datastore_tokens_are_rejected_with_quasar_configured() -> TestResult {
    let configured = host(&properties(), None)?;
    let result = execute_with_config(
        "NEWGTS 'cpu' RENAME 1 NaN NaN NaN 5 ADDVALUE 'not-a-valid-token' UPDATE [ 'also-invalid' 'cpu' {} 9 9 ] FETCH SIZE",
        Some(Arc::new(MemoryDatastore::new())),
        &configured,
    );
    assert!(
        result.is_err(),
        "configured Quasar must enforce datastore tokens, independently of CAPADD"
    );
    Ok(())
}
