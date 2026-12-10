// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Process-level tests of host configuration in the production CLI and HTTP server.

use std::error::Error;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Output};
use std::time::Duration;

use influxftl::host::{
    CAPABILITIES_VARIABLE, CAPADD_TOKENS_VARIABLE, CONFIG_VARIABLE, HTTP_BEARER_TOKEN_VARIABLE,
    METASETS_KEY_VARIABLE,
};
use influxftl::{HostConfig, HostConfigError};
use warpscript::secure_script::{
    AES_SCRIPTS_PROPERTY, AES_SECURE_SCRIPTS_PROPERTY, WarpSecureCodec,
};
use warpscript::stack::SecureCodec;

const METASETS_TEST_VECTOR: &str = "hex:000102030405060708090a0b0c0d0e0f";

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_influxftl"));
    command
        .env_remove(CAPABILITIES_VARIABLE)
        .env_remove(CAPADD_TOKENS_VARIABLE)
        .env_remove(CONFIG_VARIABLE)
        .env_remove(METASETS_KEY_VARIABLE)
        .env_remove(HTTP_BEARER_TOKEN_VARIABLE)
        .env_remove("INFLUXFTL_DATASTORE");
    command
}

fn eval(script: &str) -> io::Result<Output> {
    binary().args(["eval", script]).output()
}

#[test]
fn initial_capabilities_reach_cli_and_http_stacks() -> Result<(), Box<dyn Error>> {
    let cli_output = binary()
        .env(CAPABILITIES_VARIABLE, r#"{"limits":"configured"}"#)
        .args(["eval", "'limits' CAPGET"])
        .output()?;
    assert!(
        cli_output.status.success(),
        "the configured CLI run should succeed"
    );
    assert_eq!(cli_output.stdout, b"[\"configured\"]\n");

    let address = format!("127.0.0.1:{}", free_port()?);
    let mut server = RunningServer {
        child: binary()
            .env(CAPABILITIES_VARIABLE, r#"{"limits":"http"}"#)
            .arg("serve")
            .args(["--listen", &address])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?,
        stopped: false,
    };
    let server_stdout = server.child.stdout.take().ok_or_else(|| {
        io::Error::new(io::ErrorKind::BrokenPipe, "the server stdout was not piped")
    })?;
    let mut announcement = String::new();
    BufReader::new(server_stdout).read_line(&mut announcement)?;
    assert!(announcement.contains(&address), "{announcement}");

    let mut client = TcpStream::connect(&address)?;
    let script = "'limits' CAPCHECK";
    write!(
        client,
        "POST /api/v0/exec HTTP/1.1\r\nHost: {address}\r\nContent-Length: {}\r\n\r\n{script}",
        script.len()
    )?;
    client.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut response = String::new();
    client.read_to_string(&mut response)?;
    server.stop()?;
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert!(response.ends_with("\r\n\r\n[true]"), "{response}");
    Ok(())
}

#[test]
fn capadd_uses_an_exact_configured_token_allowlist() -> Result<(), Box<dyn Error>> {
    let result = binary()
        .env(
            CAPADD_TOKENS_VARIABLE,
            r#"{"configured-token":{".cap:limits":"configured"}}"#,
        )
        .args(["eval", "'configured-token' CAPADD 'limits' CAPGET"])
        .output()?;
    assert!(
        result.status.success(),
        "the configured token should resolve"
    );
    assert_eq!(result.stdout, b"[\"configured\"]\n");

    let denied = eval("'not-configured' CAPADD")?;
    assert!(
        !denied.status.success(),
        "an unknown token should be rejected"
    );
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("invalid token."),
        "{}",
        String::from_utf8_lossy(&denied.stderr)
    );
    Ok(())
}

#[test]
fn config_and_metasets_key_reach_script_stacks() -> Result<(), Box<dyn Error>> {
    let config = r#"{"warp.aes.metasets":"raw:ignored","warp.ident":"configured"}"#;
    let identity = binary()
        .env(CONFIG_VARIABLE, config)
        .args(["eval", "IDENT"])
        .output()?;
    assert!(identity.status.success(), "IDENT should read host config");
    assert_eq!(identity.stdout, b"[\"configured\"]\n");

    let result = binary()
        .env(CONFIG_VARIABLE, config)
        .env(METASETS_KEY_VARIABLE, METASETS_TEST_VECTOR)
        .args(["eval", "[ 'token' 'cpu' {} NaN NaN NaN 1000 ] METASET"])
        .output()?;
    assert!(
        !result.status.success(),
        "METASET needs a connected datastore"
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("METASET needs a datastore"), "{stderr}");
    assert!(
        !stderr.contains("is disabled, as no key is set"),
        "the configured key should enable the function: {stderr}"
    );
    Ok(())
}

#[test]
fn host_config_reports_typed_validation_errors() {
    let malformed_capabilities = HostConfig::from_lookup(&|name| {
        (name == CAPABILITIES_VARIABLE).then(|| OsString::from(r#"{"limits":false}"#))
    })
    .expect_err("non-string capability values should be rejected");
    assert!(matches!(
        &malformed_capabilities,
        HostConfigError::InvalidStringMap { name, .. } if *name == CAPABILITIES_VARIABLE
    ));
    assert_eq!(
        malformed_capabilities.to_string(),
        "INFLUXFTL_CAPABILITIES must be a JSON object of string values"
    );
    assert!(malformed_capabilities.source().is_some());

    let malformed_tokens = HostConfig::from_lookup(&|name| {
        (name == CAPADD_TOKENS_VARIABLE).then(|| OsString::from(r#"{"token":[]}"#))
    })
    .expect_err("token entries must be attribute objects");
    assert!(matches!(
        malformed_tokens,
        HostConfigError::InvalidTokenMap(_)
    ));
    assert_eq!(
        malformed_tokens.to_string(),
        "INFLUXFTL_CAPADD_TOKENS must map literal tokens to attribute objects"
    );

    let empty_token = HostConfig::from_lookup(&|name| {
        (name == CAPADD_TOKENS_VARIABLE).then(|| OsString::from(r#"{"":{".cap:limits":"x"}}"#))
    })
    .expect_err("empty tokens should be rejected");
    assert!(matches!(empty_token, HostConfigError::EmptyToken));
    assert_eq!(
        empty_token.to_string(),
        "INFLUXFTL_CAPADD_TOKENS contains an empty token"
    );

    let invalid_attribute = HostConfig::from_lookup(&|name| {
        (name == CAPADD_TOKENS_VARIABLE).then(|| OsString::from(r#"{"token":{"limits":"x"}}"#))
    })
    .expect_err("non-capability token attributes should be rejected");
    assert!(matches!(
        &invalid_attribute,
        HostConfigError::InvalidTokenAttribute { attribute } if attribute == "limits"
    ));
    assert_eq!(
        invalid_attribute.to_string(),
        "INFLUXFTL_CAPADD_TOKENS attributes must have a non-empty .cap: name (got \"limits\")"
    );
}

#[test]
fn secure_script_key_configuration_is_validated() {
    let valid_config =
        format!(r#"{{"{AES_SCRIPTS_PROPERTY}":"hex:000102030405060708090a0b0c0d0e0f"}}"#);
    let host_config = HostConfig::from_lookup(&|name| {
        (name == CONFIG_VARIABLE).then(|| OsString::from(&valid_config))
    })
    .expect("a valid secure-script key should configure the host codec");
    let host_debug = format!("{host_config:?}");
    assert!(
        host_debug.contains("secure_script_codec_configured: true"),
        "debug output should report that a codec is installed"
    );
    assert!(
        !host_debug.contains("000102030405060708090a0b0c0d0e0f"),
        "debug output must not expose secure-script AES key material"
    );

    let invalid_config = format!(r#"{{"{AES_SCRIPTS_PROPERTY}":"hex:01"}}"#);
    let error = HostConfig::from_lookup(&|name| {
        (name == CONFIG_VARIABLE).then(|| OsString::from(&invalid_config))
    })
    .expect_err("an AES key with an invalid length should be rejected");
    assert!(
        matches!(&error, HostConfigError::InvalidSecureScriptKey(_)),
        "invalid secure-script key configuration should retain its typed cause"
    );
    assert_eq!(
        error.to_string(),
        "warp.aes.scripts or legacy warp.aes.securescripts is invalid: secure-script AES key must be 128, 192 or 256 bits (got 1 bytes)"
    );
    assert!(error.source().is_some());
}

#[test]
fn legacy_secure_script_property_still_installs_the_codec() -> Result<(), Box<dyn Error>> {
    let config =
        format!(r#"{{"{AES_SECURE_SCRIPTS_PROPERTY}":"base64:AAECAwQFBgcICQoLDA0ODw=="}}"#);
    let host = HostConfig::from_lookup(&|name| {
        (name == CONFIG_VARIABLE).then(|| OsString::from(&config))
    })?;
    let codec = WarpSecureCodec::from_key(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15])?;
    let encoded = codec.secure("logical", "4 5 +")?;
    let result =
        influxftl::exec::execute_with_config(&format!("'{encoded}' EVALSECURE"), None, &host)?;
    assert_eq!(
        result.json, "[9]",
        "the legacy alias should install its codec"
    );
    Ok(())
}

#[test]
fn canonical_secure_script_property_takes_precedence() -> Result<(), Box<dyn Error>> {
    let canonical_key = "hex:000102030405060708090a0b0c0d0e0f";
    let legacy_key = "hex:00000000000000000000000000000000";
    let config = format!(
        r#"{{"{AES_SCRIPTS_PROPERTY}":"{canonical_key}","{AES_SECURE_SCRIPTS_PROPERTY}":"{legacy_key}"}}"#
    );
    let host = HostConfig::from_lookup(&|name| {
        (name == CONFIG_VARIABLE).then(|| OsString::from(&config))
    })?;
    let canonical_codec = WarpSecureCodec::from_config_value(canonical_key)?;
    let legacy_codec = WarpSecureCodec::from_config_value(legacy_key)?;
    let canonical_script = canonical_codec.secure("logical", "4 5 +")?;
    let legacy_script = legacy_codec.secure("logical", "4 5 +")?;

    let result = influxftl::exec::execute_with_config(
        &format!("'{canonical_script}' EVALSECURE"),
        None,
        &host,
    )?;
    assert_eq!(result.json, "[9]", "the canonical key should be used");
    assert!(
        influxftl::exec::execute_with_config(
            &format!("'{legacy_script}' EVALSECURE"),
            None,
            &host,
        )
        .is_err(),
        "the legacy key must not override the canonical key"
    );
    let debug = format!("{host:?}");
    assert!(
        !debug.contains(canonical_key),
        "debug must redact the canonical key"
    );
    assert!(
        !debug.contains(legacy_key),
        "debug must redact the legacy key"
    );
    Ok(())
}

#[test]
fn canonical_key_does_not_fall_back_to_legacy_when_invalid() {
    for invalid in ["", "hex:01"] {
        let config = format!(
            r#"{{"{AES_SCRIPTS_PROPERTY}":"{invalid}","{AES_SECURE_SCRIPTS_PROPERTY}":"hex:00000000000000000000000000000000"}}"#
        );
        let error = HostConfig::from_lookup(&|name| {
            (name == CONFIG_VARIABLE).then(|| OsString::from(&config))
        })
        .expect_err("an invalid canonical key must not fall back to the legacy key");
        assert!(
            matches!(error, HostConfigError::InvalidSecureScriptKey(_)),
            "the selected invalid key should produce a typed error"
        );
    }
}

#[test]
fn unused_legacy_key_is_not_validated() -> Result<(), Box<dyn Error>> {
    let config = format!(
        r#"{{"{AES_SCRIPTS_PROPERTY}":"hex:000102030405060708090a0b0c0d0e0f","{AES_SECURE_SCRIPTS_PROPERTY}":"invalid"}}"#
    );
    let host = HostConfig::from_lookup(&|name| {
        (name == CONFIG_VARIABLE).then(|| OsString::from(&config))
    })?;
    let result = influxftl::exec::execute_with_config(
        "'logical' SECUREKEY '4 5 +' SECURE EVALSECURE",
        None,
        &host,
    )?;
    assert_eq!(
        result.json, "[9]",
        "an unused invalid alias must not prevent execution"
    );
    Ok(())
}

#[test]
fn selected_secure_script_key_errors_are_typed_and_redacted() {
    for property in [AES_SCRIPTS_PROPERTY, AES_SECURE_SCRIPTS_PROPERTY] {
        for key in [
            "raw:private-test-value",
            "hex:private-test-value",
            "base64:private-test-value",
            "hex:01",
        ] {
            let config = format!(r#"{{"{property}":"{key}"}}"#);
            let error = HostConfig::from_lookup(&|name| {
                (name == CONFIG_VARIABLE).then(|| OsString::from(&config))
            })
            .expect_err("a selected invalid secure-script key must be rejected");
            assert!(
                matches!(&error, HostConfigError::InvalidSecureScriptKey(_)),
                "invalid keys should retain their typed cause"
            );
            assert!(
                !error.to_string().contains(key),
                "display must redact the key"
            );
            assert!(
                !format!("{error:?}").contains(key),
                "debug must redact the key"
            );
            assert!(
                error.source().is_some(),
                "the key error should retain its cause"
            );
        }
    }
}

#[test]
fn secure_scripts_are_disabled_without_a_key() {
    let host = HostConfig::from_lookup(&|_| None).expect("an empty host config should be valid");
    assert!(
        influxftl::exec::execute_with_config("'1' SECURE", None, &host).is_err(),
        "SECURE should fail when neither property is configured"
    );
}

#[test]
fn secure_script_codec_reaches_cli_and_http_stacks() -> Result<(), Box<dyn Error>> {
    let config = format!(r#"{{"{AES_SCRIPTS_PROPERTY}":"hex:000102030405060708090a0b0c0d0e0f"}}"#);
    let script = "'logical' SECUREKEY '4 5 +' SECURE EVALSECURE";
    let cli_result = binary()
        .env(CONFIG_VARIABLE, &config)
        .args(["eval", script])
        .output()?;
    assert!(
        cli_result.status.success(),
        "SECURE and EVALSECURE should work in the configured CLI: {}",
        String::from_utf8_lossy(&cli_result.stderr)
    );
    assert_eq!(cli_result.stdout, b"[9]\n");

    let address = format!("127.0.0.1:{}", free_port()?);
    let mut server = RunningServer {
        child: binary()
            .env(CONFIG_VARIABLE, &config)
            .arg("serve")
            .args(["--listen", &address])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?,
        stopped: false,
    };
    let server_stdout = server.child.stdout.take().ok_or_else(|| {
        io::Error::new(io::ErrorKind::BrokenPipe, "the server stdout was not piped")
    })?;
    let mut announcement = String::new();
    BufReader::new(server_stdout).read_line(&mut announcement)?;
    assert!(announcement.contains(&address), "{announcement}");

    let mut client = TcpStream::connect(&address)?;
    write!(
        client,
        "POST /api/v0/exec HTTP/1.1\r\nHost: {address}\r\nContent-Length: {}\r\n\r\n{script}",
        script.len()
    )?;
    client.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut response = String::new();
    client.read_to_string(&mut response)?;
    server.stop()?;
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert!(response.ends_with("\r\n\r\n[9]"), "{response}");
    Ok(())
}

#[test]
fn http_bearer_token_is_validated_and_kept_out_of_debug() {
    let secret = "high_entropy-token+/==";
    let config = HostConfig::from_lookup(&|name| {
        (name == HTTP_BEARER_TOKEN_VARIABLE).then(|| OsString::from(secret))
    })
    .expect("a valid bearer token should configure endpoint authentication");
    let debug = format!("{config:?}");
    assert!(debug.contains("http_bearer_auth_configured: true"));
    assert!(
        !debug.contains(secret),
        "debug output must not reveal the endpoint credential"
    );

    for candidate in ["", "=leading", "bad token", "token=padding-more"] {
        let error = HostConfig::from_lookup(&|name| {
            (name == HTTP_BEARER_TOKEN_VARIABLE).then(|| OsString::from(candidate))
        })
        .expect_err("malformed bearer tokens should be rejected");
        assert!(matches!(error, HostConfigError::InvalidHttpBearerToken));
    }
}

#[test]
fn an_unauthenticated_wildcard_listener_fails_before_announcement() -> Result<(), Box<dyn Error>> {
    let result = binary().args(["serve", "--listen", "0.0.0.0:0"]).output()?;
    assert!(!result.status.success(), "the listener should be refused");
    assert!(
        result.stdout.is_empty(),
        "a refused listener must not be announced"
    );
    assert!(
        String::from_utf8_lossy(&result.stderr).contains(HTTP_BEARER_TOKEN_VARIABLE),
        "the refusal should explain the required setting: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn host_config_reports_non_utf8_settings_as_typed_errors() {
    use std::os::unix::ffi::OsStringExt;

    let error = HostConfig::from_lookup(&|name| {
        (name == CONFIG_VARIABLE).then(|| OsString::from_vec(vec![0xff]))
    })
    .expect_err("non-UTF-8 settings should be rejected");
    assert!(matches!(
        error,
        HostConfigError::NonUtf8Setting { name } if name == CONFIG_VARIABLE
    ));
    assert_eq!(error.to_string(), "INFLUXFTL_CONFIG is not UTF-8");

    let bearer_error = HostConfig::from_lookup(&|name| {
        (name == HTTP_BEARER_TOKEN_VARIABLE).then(|| OsString::from_vec(vec![0xff]))
    })
    .expect_err("a non-UTF-8 bearer credential should be rejected");
    assert!(matches!(
        bearer_error,
        HostConfigError::NonUtf8Setting { name } if name == HTTP_BEARER_TOKEN_VARIABLE
    ));
    assert_eq!(
        bearer_error.to_string(),
        "INFLUXFTL_HTTP_BEARER_TOKEN is not UTF-8"
    );
}

#[test]
fn malformed_host_configuration_fails_before_running_scripts() -> Result<(), Box<dyn Error>> {
    let result = binary()
        .env(CAPABILITIES_VARIABLE, "not-json")
        .args(["eval", "1"])
        .output()?;
    assert!(!result.status.success(), "invalid JSON should be rejected");
    assert!(result.stdout.is_empty(), "no script should have run");
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .contains("INFLUXFTL_CAPABILITIES must be a JSON object of string values"),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(())
}

fn free_port() -> io::Result<u16> {
    TcpListener::bind("127.0.0.1:0")?
        .local_addr()
        .map(|address| address.port())
}

struct RunningServer {
    child: Child,
    stopped: bool,
}

impl RunningServer {
    fn stop(&mut self) -> io::Result<()> {
        if self.stopped {
            return Ok(());
        }
        let kill_result = self.child.kill();
        let wait_result = self.child.wait();
        self.stopped = true;
        kill_result?;
        wait_result.map(|_| ())
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        // Cleanup is best-effort so an assertion failure remains the reported test failure.
        if let Err(error) = self.stop() {
            eprintln!("test server cleanup could not stop the process: {error}");
        }
    }
}
