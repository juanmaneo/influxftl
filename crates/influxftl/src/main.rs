// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! `influxftl` — WarpScript / WarpLib for InfluxDB 3.

use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let call_config = match warpscript::call::config_from(&|name| std::env::var_os(name)) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("influxftl: {err}");
            return ExitCode::FAILURE;
        }
    };
    warpscript::call::configure(call_config);
    let host_config = match influxftl::HostConfig::from_lookup(&|name| std::env::var_os(name)) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("influxftl: {err}");
            return ExitCode::FAILURE;
        }
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    let datastore = match influxftl::datastore_from(&|name| std::env::var_os(name)) {
        Ok(datastore) => datastore,
        Err(err) => {
            eprintln!("influxftl: {err:#}");
            return ExitCode::FAILURE;
        }
    };
    let mut streams = influxftl::Io {
        stdin: &mut stdin,
        stdout: &mut stdout,
        datastore,
    };
    match influxftl::run_with_config(&args, &mut streams, None, &host_config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("influxftl: {err:#}");
            ExitCode::FAILURE
        }
    }
}
