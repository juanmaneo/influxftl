// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2026 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! `CALL`: pooled subprocesses using Warp 10's line-oriented URL-encoded protocol.

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::call::CallError;
use crate::error::fault::NumberFormatError;
use crate::error::{Error, Result};
use crate::stack::Stack;
use crate::value::Value;

/// CALL process-pool settings, corresponding to Warp 10's static CALL settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallConfig {
    /// Directory containing executable subprograms. None disables CALL.
    pub directory: Option<PathBuf>,
    /// Maximum process capacity accepted from a subprogram; default 1.
    pub max_capacity: i32,
    /// Maximum time to wait for a pooled process, in milliseconds; default 10,000.
    pub max_wait_ms: i64,
}

impl Default for CallConfig {
    fn default() -> Self {
        Self {
            directory: None,
            max_capacity: 1,
            max_wait_ms: 10_000,
        }
    }
}

static CONFIG: OnceLock<RwLock<CallConfig>> = OnceLock::new();
static POOLS: OnceLock<Mutex<HashMap<String, Arc<ProcessPool>>>> = OnceLock::new();

#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

fn config_cell() -> &'static RwLock<CallConfig> {
    CONFIG.get_or_init(|| RwLock::new(CallConfig::default()))
}

/// Replace the process-wide CALL configuration, normally once during host startup.
pub fn configure(config: CallConfig) {
    if let Ok(mut current) = config_cell().write() {
        *current = config;
    }
}

/// Read the CALL configuration from the environment lookup provided by the host.
///
/// # Errors
///
/// An invalid integer setting.
pub fn config_from(
    lookup: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> std::result::Result<CallConfig, String> {
    fn integer<T: std::str::FromStr>(
        lookup: &dyn Fn(&str) -> Option<std::ffi::OsString>,
        key: &str,
        default: T,
    ) -> std::result::Result<T, String>
    where
        T::Err: std::fmt::Display,
    {
        let Some(value) = lookup(key) else {
            return Ok(default);
        };
        let value = value
            .into_string()
            .map_err(|_| format!("{key} is not UTF-8"))?;
        value
            .parse()
            .map_err(|err| format!("{key}: invalid value '{value}': {err}"))
    }

    let directory = lookup("INFLUXFTL_CALL_DIRECTORY").map(PathBuf::from);
    let max_capacity = integer(lookup, "INFLUXFTL_CALL_MAXCAPACITY", 1_i32)?;
    let max_wait_ms = integer(lookup, "INFLUXFTL_CALL_MAXWAIT", 10_000_i64)?;
    Ok(CallConfig {
        directory,
        max_capacity,
        max_wait_ms,
    })
}

/// Execute the registered `CALL` stack function using the host's current configuration.
pub fn apply(stack: &mut Stack) -> Result<()> {
    let subprogram = stack.pop()?;
    let arguments = stack.pop()?;
    let (Value::String(subprogram), Value::String(arguments)) = (subprogram, arguments) else {
        return Err(Error::usage(
            "CALL",
            "expects a subprogram name on top of an argument string.",
        ));
    };
    let config = config_cell()
        .read()
        .map_err(|_| Error::usage("CALL", "configuration is unavailable."))?
        .clone();
    let max_wait = match stack.capability("call.maxwait") {
        Some(value) => value
            .parse::<i64>()
            .map_err(|_| NumberFormatError::InvalidInput(value.to_owned()))?,
        None => config.max_wait_ms,
    };
    let result = invoke(&subprogram, &arguments, &config, max_wait)?;
    stack.push(result);
    Ok(())
}

fn invoke(name: &str, arguments: &str, config: &CallConfig, max_wait_ms: i64) -> Result<String> {
    let directory = config.directory.as_deref().ok_or(CallError::Disabled)?;
    let path = resolve(directory, name)?;
    let pool = {
        let pools = POOLS.get_or_init(|| Mutex::new(HashMap::new()));
        let mut pools = pools
            .lock()
            .map_err(|_| Error::usage("CALL", "process pool is unavailable."))?;
        Arc::clone(
            pools
                .entry(name.to_owned())
                .or_insert_with(|| Arc::new(ProcessPool::new(path, config.max_capacity))),
        )
    };

    // Warp 10 retries I/O failures twice. Protocol failures (including EOF and malformed replies)
    // are WarpScript exceptions and are not retried.
    let mut last_io = None;
    for _ in 0..2 {
        match pool.call(arguments, max_wait_ms) {
            Ok(result) => return Ok(result),
            Err(CallFailure::Script(error)) => return Err(error),
            Err(CallFailure::Io(error)) => last_io = Some(error),
        }
    }
    let error = last_io.unwrap_or_else(|| io::Error::other("CALL failed without an I/O error"));
    Err(Error::wrapped(Error::Io(error.into())))
}

fn resolve(directory: &Path, name: &str) -> Result<PathBuf> {
    let root = if directory.is_absolute() {
        directory.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(directory)
    };
    // `File(root, absoluteChild)` in the oracle is treated as a path under root for this use.
    let relative = name.trim_start_matches(['/', '\\']);
    let path = root.join(relative);
    let executable = path.exists() && can_execute(&path);
    if !executable {
        return Err(CallError::InvalidSubprogram(name.to_owned()).into());
    }
    if Path::new(name)
        .components()
        .any(|part| part == Component::ParentDir)
    {
        return Err(CallError::OutsideDirectory.into());
    }
    Ok(path)
}

#[cfg(unix)]
fn can_execute(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn can_execute(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}

struct ProcessPool {
    path: PathBuf,
    max_capacity: i32,
    state: Mutex<PoolState>,
    available: Condvar,
}

struct PoolState {
    processes: VecDeque<Subprocess>,
    capacity: i32,
    loaned: usize,
}

struct Subprocess {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<io::Result<Option<String>>>,
}

impl ProcessPool {
    fn new(path: PathBuf, max_capacity: i32) -> Self {
        Self {
            path,
            max_capacity,
            state: Mutex::new(PoolState {
                processes: VecDeque::new(),
                capacity: 0,
                loaned: 0,
            }),
            available: Condvar::new(),
        }
    }

    fn call(&self, arguments: &str, max_wait_ms: i64) -> std::result::Result<String, CallFailure> {
        let mut process = match self.acquire(max_wait_ms) {
            Ok(process) => process,
            Err(error) if error.to_string() == "CALL_CAPACITY_LINE_MISSING" => {
                return Err(CallFailure::Script(
                    CallError::MissingCapacity {
                        path: format!("[{}]", self.path.display()),
                    }
                    .into(),
                ));
            }
            Err(error) => {
                if let Some(capacity) = error.to_string().strip_prefix("CALL_CAPACITY_INVALID:") {
                    return Err(CallFailure::Script(
                        NumberFormatError::InvalidInput(capacity.to_owned()).into(),
                    ));
                }
                return Err(CallFailure::Io(error));
            }
        };
        let result = Self::exchange(&mut process, arguments);
        self.release(process);
        result
    }

    fn acquire(&self, max_wait_ms: i64) -> io::Result<Subprocess> {
        let deadline = Instant::now() + Duration::from_millis(max_wait_ms.max(0) as u64);
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("CALL pool poisoned"))?;
        loop {
            while let Some(mut process) = state.processes.pop_front() {
                if process.child.try_wait()?.is_none() {
                    state.loaned += 1;
                    return Ok(process);
                }
            }
            if state.capacity <= 0 || state.processes.len() + state.loaned < state.capacity as usize
            {
                let process = self.spawn(&mut state)?;
                state.loaned += 1;
                return Ok(process);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Timed out waiting for available process.",
                ));
            }
            let (next, timeout) = self
                .available
                .wait_timeout(state, deadline - now)
                .map_err(|_| io::Error::other("CALL pool poisoned"))?;
            state = next;
            if timeout.timed_out() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Timed out waiting for available process.",
                ));
            }
        }
    }

    fn spawn(&self, state: &mut PoolState) -> io::Result<Subprocess> {
        let mut child = Command::new(&self.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("CALL subprocess stdout unavailable"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("CALL subprocess stdin unavailable"))?;
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                if !forward_line(&sender, line) {
                    return;
                }
            }
            let _ = sender.send(Ok(None));
        });
        let mut process = Subprocess {
            child,
            stdin,
            lines,
        };
        let capacity = match process.lines.recv() {
            Ok(Ok(Some(line))) => line,
            Ok(Err(error)) => return Err(error),
            // The reader always ends with `Ok(None)`; a closed channel means the same.
            Ok(Ok(None)) | Err(_) => {
                let _ = process.child.kill();
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "CALL_CAPACITY_LINE_MISSING",
                ));
            }
        };
        state.capacity = match capacity.parse::<i32>() {
            Ok(capacity) => capacity,
            Err(_) => {
                let _ = process.child.kill();
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("CALL_CAPACITY_INVALID:{capacity}"),
                ));
            }
        };
        if state.capacity > self.max_capacity || state.capacity < 0 {
            state.capacity = self.max_capacity;
        }
        Ok(process)
    }

    fn exchange(
        process: &mut Subprocess,
        arguments: &str,
    ) -> std::result::Result<String, CallFailure> {
        // Drop protocol lines left by the previous request, as CALL does with BufferedReader.ready().
        while matches!(process.lines.try_recv(), Ok(Ok(Some(_)))) {}
        process
            .stdin
            .write_all(url_encode(arguments).as_bytes())
            .and_then(|()| process.stdin.write_all(b"\n"))
            .and_then(|()| process.stdin.flush())
            .map_err(CallFailure::Io)?;
        let reply = process
            .lines
            .recv()
            .map_err(|_| CallFailure::Script(CallError::Died.into()))?
            .map_err(CallFailure::Io)?
            .ok_or_else(|| CallFailure::Script(CallError::Died.into()))?;
        if let Some(error) = reply.strip_prefix(' ') {
            return Err(CallFailure::Script(
                CallError::Reply(url_decode(error).map_err(CallFailure::Script)?).into(),
            ));
        }
        url_decode(&reply).map_err(CallFailure::Script)
    }

    fn release(&self, mut process: Subprocess) {
        if let Ok(mut state) = self.state.lock() {
            let alive = process
                .child
                .try_wait()
                .is_ok_and(|status| status.is_none());
            if alive {
                state.processes.push_back(process);
            }
            state.loaned = state.loaned.saturating_sub(1);
            self.available.notify_one();
        }
    }
}

enum CallFailure {
    Io(io::Error),
    Script(Error),
}

fn forward_line(
    sender: &mpsc::Sender<io::Result<Option<String>>>,
    line: io::Result<String>,
) -> bool {
    sender.send(line.map(Some)).is_ok()
}

fn url_encode(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'*') {
            output.push(char::from(byte));
        } else {
            output.push('%');
            output.push(char::from(b"0123456789ABCDEF"[usize::from(byte >> 4)]));
            output.push(char::from(b"0123456789ABCDEF"[usize::from(byte & 0x0f)]));
        }
    }
    output
}

fn url_decode(input: &str) -> Result<String> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            b'%' => {
                if index + 2 >= bytes.len() {
                    return Err(CallError::InvalidEscape(
                        "URLDecoder: Incomplete trailing escape (%) pattern".to_owned(),
                    )
                    .into());
                }
                let hi = hex(bytes[index + 1]);
                let lo = hex(bytes[index + 2]);
                match (hi, lo) {
                    (Some(hi), Some(lo)) => decoded.push((hi << 4) | lo),
                    _ => {
                        let bad = String::from_utf8_lossy(&bytes[index + 1..index + 3]);
                        return Err(CallError::InvalidEscape(format!(
                            "URLDecoder: Illegal hex characters in escape (%) pattern - For input string: \"{bad}\""
                        ))
                        .into());
                    }
                }
                index += 3;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded).map_err(|_| {
        CallError::InvalidEscape("URLDecoder: malformed UTF-8 input".to_owned()).into()
    })
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(all(test, unix))]
#[path = "call_tests.rs"]
mod call_tests;
