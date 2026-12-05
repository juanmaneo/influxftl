use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{MutexGuard, PoisonError};

use super::{CallConfig, TEST_LOCK};
use crate::stack::Stack;
use crate::value::Value;

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

// The guard is held only for its RAII effect: it serializes fixtures.
struct TestDir {
    path: PathBuf,
    _guard: MutexGuard<'static, ()>,
}

impl TestDir {
    fn new() -> io::Result<Self> {
        let guard = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let number = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("influxftl-call-{}-{number}", std::process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self {
            path,
            _guard: guard,
        })
    }

    fn script(&self, name: &str, body: &str) -> io::Result<()> {
        let path = self.path.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n"))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // Cleanup is best effort because Drop cannot report an I/O error.
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn config(dir: &TestDir) -> CallConfig {
    CallConfig {
        directory: Some(dir.path.clone()),
        max_capacity: 1,
        max_wait_ms: 1_000,
    }
}

fn apply_call(
    name: &str,
    arguments: &str,
    config: &CallConfig,
    max_wait_ms: i64,
) -> crate::error::Result<Option<String>> {
    super::configure(config.clone());
    let mut stack = Stack::new();
    stack
        .capabilities_mut()
        .insert("call.maxwait".into(), max_wait_ms.to_string());
    stack.push(arguments);
    stack.push(name);
    super::apply(&mut stack)?;
    Ok(match stack.pop()? {
        Value::String(reply) => Some(reply.to_string()),
        _ => None,
    })
}

#[test]
fn warp_url_encoding_and_decoding() -> io::Result<()> {
    let dir = TestDir::new()?;
    dir.script("url.sh", "echo 1\nIFS= read -r line\necho \"$line\"")?;
    assert_eq!(
        apply_call("url.sh", "AZaz09-_. *~+é", &config(&dir), 100)
            .expect("CALL should round-trip the encoded argument"),
        Some("AZaz09-_. *~+é".to_owned())
    );
    dir.script("bad-url.sh", "echo 1\nread line\necho '%zz'")?;
    assert_eq!(
        apply_call("bad-url.sh", "", &config(&dir), 100)
            .expect_err("invalid reply escape should fail")
            .to_string(),
        "URLDecoder: Illegal hex characters in escape (%) pattern - For input string: \"zz\""
    );
    Ok(())
}

#[test]
fn echo_and_error_reply_follow_the_protocol() -> io::Result<()> {
    let dir = TestDir::new()?;
    dir.script("echo.sh", "echo 1\nIFS= read -r line\necho \"ans:$line\"")?;
    dir.script("err.sh", "echo 1\nread line\necho ' boom%20here%21'")?;
    assert_eq!(
        apply_call("echo.sh", "hello there", &config(&dir), 1_000).expect("echo"),
        Some("ans:hello there".to_owned())
    );
    assert_eq!(
        apply_call("err.sh", "x", &config(&dir), 1_000)
            .expect_err("reply error")
            .to_string(),
        "boom here!"
    );
    Ok(())
}

#[test]
fn process_is_reused_and_stale_output_is_drained() -> io::Result<()> {
    let dir = TestDir::new()?;
    dir.script(
        "reuse.sh",
        "echo 1\nIFS= read -r first\necho \"ans:$first\"\necho stale\nsleep 0.05\nIFS= read -r second\necho \"ans:$second\"",
    )?;
    let config = config(&dir);
    assert_eq!(
        apply_call("reuse.sh", "one", &config, 1_000).expect("first reply"),
        Some("ans:one".to_owned())
    );
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(
        apply_call("reuse.sh", "two", &config, 1_000).expect("second reply"),
        Some("ans:two".to_owned())
    );
    Ok(())
}

#[test]
fn a_cached_process_that_exits_is_replaced_on_the_next_call() -> io::Result<()> {
    let dir = TestDir::new()?;
    dir.script(
        "short-lived.sh",
        "echo 1\nIFS= read -r line\necho \"reply:$line\"\nsleep 0.05",
    )?;
    let settings = config(&dir);
    assert_eq!(
        apply_call("short-lived.sh", "first", &settings, 1_000).expect("first reply"),
        Some("reply:first".to_owned())
    );
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(
        apply_call("short-lived.sh", "second", &settings, 1_000).expect("replacement reply"),
        Some("reply:second".to_owned())
    );
    Ok(())
}

#[test]
fn a_dropped_receiver_stops_forwarding_subprocess_output() {
    let (sender, receiver) = std::sync::mpsc::channel();
    drop(receiver);
    assert!(!super::forward_line(&sender, Ok("output".to_owned())));
}

#[test]
fn a_busy_pool_times_out_after_the_wait() -> io::Result<()> {
    let dir = TestDir::new()?;
    dir.script("busy.sh", "echo 1\nIFS= read -r line")?;
    let pool = super::ProcessPool::new(dir.path.join("busy.sh"), 1);
    let held = pool.acquire(1_000)?;
    let err = pool
        .acquire(10)
        .err()
        .expect("the only process is still loaned");
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    pool.release(held);
    Ok(())
}

#[test]
fn a_wait_timeout_returns_timed_out_when_deadline_not_yet_passed() -> io::Result<()> {
    let dir = TestDir::new()?;
    dir.script("busy.sh", "echo 1\nIFS= read -r line")?;
    let pool = super::ProcessPool::new(dir.path.join("busy.sh"), 1);
    let held = pool.acquire(1_000)?;
    // Give the first process a moment to be fully acquired.
    std::thread::sleep(std::time::Duration::from_millis(10));
    // Deadline is 50ms away; wait_timeout will be called with ~50ms and should time out.
    let err = pool
        .acquire(50)
        .err()
        .expect("wait_timeout should time out");
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    pool.release(held);
    Ok(())
}

#[test]
fn a_reader_whose_receiver_is_gone_stops_at_the_next_line() -> io::Result<()> {
    let dir = TestDir::new()?;
    dir.script("late.sh", "echo 1\nsleep 0.2\necho late")?;
    let pool = super::ProcessPool::new(dir.path.join("late.sh"), 1);
    let mut state = pool.state.lock().expect("pool state");
    let process = pool.spawn(&mut state)?;
    drop(state);
    let super::Subprocess {
        mut child, lines, ..
    } = process;
    drop(lines);
    child.wait()?;
    Ok(())
}

#[test]
fn url_decode_converts_form_plus_to_space() {
    assert_eq!(super::url_decode("a+b").expect("decode"), "a b");
}

#[test]
fn release_drops_a_process_when_pool_state_is_poisoned() -> io::Result<()> {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let dir = TestDir::new()?;
    dir.script("waiting.sh", "echo 1\nIFS= read -r line")?;
    let pool = super::ProcessPool::new(dir.path.join("waiting.sh"), 1);
    let mut state = pool.state.lock().expect("pool state");
    let process = pool.spawn(&mut state)?;
    drop(state);

    let panic = catch_unwind(AssertUnwindSafe(|| {
        let _state = pool.state.lock().expect("pool state");
        panic!("poison the local test pool");
    }));
    assert!(panic.is_err());
    pool.release(process);
    Ok(())
}

#[test]
fn missing_bad_capacity_and_eof_are_reported() -> io::Result<()> {
    let dir = TestDir::new()?;
    dir.script("empty.sh", "exit 0")?;
    dir.script("badcap.sh", "echo abc")?;
    dir.script("die.sh", "echo 1\nread line\nexit 0")?;
    let config = config(&dir);
    let missing_capacity = apply_call("empty.sh", "", &config, 1_000).expect_err("missing cap");
    assert!(
        missing_capacity
            .to_string()
            .contains("did not return its configured capacity")
    );
    assert!(missing_capacity.is_runtime());
    assert_eq!(
        crate::error::compat::exception_class(&missing_capacity),
        "java.lang.RuntimeException"
    );
    assert_eq!(
        apply_call("badcap.sh", "", &config, 1_000)
            .expect_err("bad cap")
            .to_string(),
        "For input string: \"abc\""
    );
    assert_eq!(
        apply_call("die.sh", "", &config, 1_000)
            .expect_err("died")
            .to_string(),
        "CALL subprogram died unexpectedly."
    );
    Ok(())
}

#[test]
fn stack_pop_order_type_check_and_disabled_configuration() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    super::configure(CallConfig::default());
    let mut stack = Stack::new();
    assert_eq!(
        super::apply(&mut stack)
            .expect_err("first pop must fail")
            .to_string(),
        "Empty stack."
    );
    stack.push(1);
    assert_eq!(
        super::apply(&mut stack)
            .expect_err("second pop")
            .to_string(),
        "Empty stack."
    );

    stack.push("arguments");
    stack.push(1);
    assert_eq!(
        super::apply(&mut stack).expect_err("bad types").to_string(),
        "CALL expects a subprogram name on top of an argument string."
    );

    stack.push("arguments");
    stack.push("program");
    assert_eq!(
        super::apply(&mut stack).expect_err("disabled").to_string(),
        "CALL configuration key 'warpscript.call.directory' not set, CALL disabled."
    );
}

#[test]
fn executable_validation_and_parent_traversal() -> io::Result<()> {
    let dir = TestDir::new()?;
    fs::write(dir.path.join("plain.sh"), "echo 1")?;
    assert_eq!(
        apply_call("plain.sh", "", &config(&dir), 100)
            .expect_err("not executable")
            .to_string(),
        "CALL invalid subprogram 'plain.sh'."
    );
    let relative_config = CallConfig {
        directory: Some(PathBuf::from(".")),
        ..config(&dir)
    };
    assert_eq!(
        apply_call("missing-call-fixture.sh", "", &relative_config, 100)
            .expect_err("missing program in relative directory must fail")
            .to_string(),
        "CALL invalid subprogram 'missing-call-fixture.sh'."
    );
    let nested = dir.path.join("nested");
    fs::create_dir(&nested)?;
    dir.script("outside.sh", "echo 1")?;
    let nested_config = CallConfig {
        directory: Some(nested),
        max_capacity: 1,
        max_wait_ms: 100,
    };
    assert_eq!(
        apply_call("../outside.sh", "", &nested_config, 100)
            .expect_err("outside")
            .to_string(),
        "CALL invalid subprogram, not in the correct directory."
    );
    Ok(())
}

#[test]
fn config_integer_errors_identify_the_setting() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    for key in ["INFLUXFTL_CALL_MAXCAPACITY", "INFLUXFTL_CALL_MAXWAIT"] {
        for (value, message) in [
            (OsString::from("invalid"), "invalid value"),
            (OsString::from_vec(vec![255]), "not UTF-8"),
        ] {
            let error = super::config_from(&|name| (name == key).then(|| value.clone()))
                .expect_err("invalid integer setting must fail");
            assert!(
                error.contains(key) && error.contains(message),
                "unexpected error: {error}"
            );
        }
    }
}

#[test]
fn config_accepts_valid_integer_settings() {
    let settings = super::config_from(&|key| match key {
        "INFLUXFTL_CALL_MAXCAPACITY" => Some("3".into()),
        "INFLUXFTL_CALL_MAXWAIT" => Some("42".into()),
        "INFLUXFTL_CALL_DIRECTORY" => Some("programs".into()),
        _ => None,
    })
    .expect("valid settings should parse");
    assert_eq!(settings.max_capacity, 3, "capacity should parse");
    assert_eq!(settings.max_wait_ms, 42, "wait should parse");
    assert_eq!(
        settings.directory,
        Some(PathBuf::from("programs")),
        "directory should be retained"
    );
}

#[test]
fn invalid_maxwait_capability_is_rejected() {
    let mut stack = Stack::new();
    stack
        .capabilities_mut()
        .insert("call.maxwait".into(), "invalid".into());
    stack.push("arguments");
    stack.push("program");
    assert_eq!(
        super::apply(&mut stack)
            .expect_err("invalid wait must fail")
            .to_string(),
        "For input string: \"invalid\""
    );
}

#[test]
fn malformed_reply_escapes_are_reported() -> io::Result<()> {
    let dir = TestDir::new()?;
    dir.script("incomplete-escape.sh", "echo 1\nread line\necho '%'")?;
    dir.script("invalid-utf8-reply.sh", "echo 1\nread line\necho '%FF'")?;
    for (name, message) in [
        ("incomplete-escape.sh", "Incomplete trailing escape"),
        ("invalid-utf8-reply.sh", "malformed UTF-8"),
    ] {
        let error =
            apply_call(name, "", &config(&dir), 100).expect_err("malformed reply should fail");
        assert!(
            error.to_string().contains(message),
            "unexpected error: {error}"
        );
    }
    Ok(())
}

#[test]
fn invalid_stdout_encoding_is_reported() -> io::Result<()> {
    let dir = TestDir::new()?;
    dir.script("invalid-stdout.sh", "printf '\\377\\n'")?;
    let error = apply_call("invalid-stdout.sh", "", &config(&dir), 100)
        .expect_err("invalid UTF-8 capacity must fail");
    assert!(
        error.to_string().contains("UTF-8"),
        "unexpected error: {error}"
    );
    Ok(())
}

#[test]
fn invalid_capacity_with_trailing_output_is_reported() -> io::Result<()> {
    let dir = TestDir::new()?;
    dir.script("trailing.sh", "echo abc\necho more\necho more\nsleep 0.05")?;
    let error =
        apply_call("trailing.sh", "", &config(&dir), 100).expect_err("invalid capacity must fail");
    assert!(
        error.to_string().contains("For input string: \"abc\""),
        "unexpected error: {error}"
    );
    Ok(())
}

#[test]
fn exhausted_pool_reports_immediate_and_timed_waits() -> io::Result<()> {
    use std::time::{Duration, Instant};

    let dir = TestDir::new()?;
    dir.script("busy.sh", "echo 2\nread line\n: > \"$0.ready\"\nwhile [ ! -f \"$0.release\" ]; do sleep 0.01; done\necho done")?;
    let settings = config(&dir);
    std::thread::scope(|scope| -> io::Result<()> {
        let active = scope.spawn(|| apply_call("busy.sh", "first", &settings, 100));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dir.path.join("busy.sh.ready").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let ready = dir.path.join("busy.sh.ready").exists();
        let results =
            ready.then(|| [0, 20].map(|wait| apply_call("busy.sh", "second", &settings, wait)));
        fs::write(dir.path.join("busy.sh.release"), "")?;
        assert_eq!(
            active
                .join()
                .expect("join active call")
                .expect("finish active call"),
            Some("done".to_owned())
        );
        for result in results.expect("subprocess must signal readiness") {
            let error = result.expect_err("exhausted pool must time out");
            assert!(
                error
                    .to_string()
                    .contains("Timed out waiting for available process"),
                "unexpected error: {error}"
            );
        }
        Ok(())
    })
}

#[test]
fn configured_apply_pushes_the_reply() -> io::Result<()> {
    const CHILD: &str = "INFLUXFTL_CALL_APPLY_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "call::call_tests::configured_apply_pushes_the_reply",
                "--color=never",
            ])
            .env(CHILD, "1")
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success()
                && stdout
                    .lines()
                    .any(|line| line.starts_with("test result: ok. 1 passed;")),
            "isolated test failed or ran no tests: {stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }
    let dir = TestDir::new()?;
    dir.script("configured.sh", "echo 1\nread line\necho reply")?;
    super::configure(config(&dir));
    let mut stack = Stack::new();
    stack
        .capabilities_mut()
        .insert("call.maxwait".into(), "42".into());
    stack.push("arguments");
    stack.push("configured.sh");
    super::apply(&mut stack).expect("configured CALL should succeed");
    assert!(
        matches!(stack.pop().expect("CALL should push a reply"), crate::value::Value::String(reply) if reply.as_ref() == "reply")
    );

    dir.script("missing-capacity.sh", "exit 0")?;
    dir.script("invalid-capacity.sh", "echo not-a-number")?;
    for (program, expected) in [
        (
            "missing-capacity.sh",
            "did not return its configured capacity",
        ),
        ("invalid-capacity.sh", "For input string: \"not-a-number\""),
    ] {
        let mut stack = Stack::new();
        stack.push("");
        stack.push(program);
        let error = super::apply(&mut stack).expect_err("bad capacity must fail through CALL");
        assert!(
            error.to_string().contains(expected),
            "unexpected CALL error for {program}: {error}"
        );
    }
    Ok(())
}
