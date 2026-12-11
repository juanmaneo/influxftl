// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.

//! Wire-level write contracts through the production InfluxDB transport.

use std::error::Error;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use influxftl::influx::InfluxError;
use influxftl::influx::client::{Endpoint, HttpClient};
use influxftl::influx::transport::{HttpTransport, Transport};

type TestError = Box<dyn Error + Send + Sync>;

#[derive(Debug, thiserror::Error)]
#[error("test HTTP server panicked")]
struct ServerPanicked;

#[derive(Debug)]
struct WriteExchange {
    request: String,
    result: Result<(), InfluxError>,
}

fn write_exchange(status: &str, body: &str) -> Result<WriteExchange, TestError> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = Endpoint::parse(&format!("http://{}", listener.local_addr()?))?;
    let transport = HttpTransport::new(
        HttpClient::new(endpoint, Duration::from_secs(5)),
        "my db".into(),
        None,
    )?;
    thread::scope(|scope| {
        let server = scope.spawn(move || -> Result<String, TestError> {
            let (mut stream, _) = listener.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            stream.set_write_timeout(Some(Duration::from_secs(5)))?;
            let mut reader = BufReader::new(&mut stream);
            let mut head = String::new();
            let mut length = None;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line)? == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "missing request headers",
                    )
                    .into());
                }
                head.push_str(&line);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = Some(value.trim().parse::<usize>()?);
                }
            }
            let count = length.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length")
            })?;
            let mut data = vec![0; count];
            reader.read_exact(&mut data)?;
            head.push_str(std::str::from_utf8(&data)?);
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )?;
            stream.flush()?;
            Ok(head)
        });
        let result = transport.write("cpu value=1i 1\ncpu value=2i 2");
        let request = server.join().map_err(|_| ServerPanicked)??;
        Ok(WriteExchange { request, result })
    })
}

#[test]
fn every_write_explicitly_disables_partial_acceptance() -> Result<(), TestError> {
    let exchange = write_exchange("204 No Content", "")?;
    exchange.result?;
    assert!(
        exchange.request.starts_with("POST /api/v3/write_lp?db=my%20db&precision=nanosecond&accept_partial=false HTTP/1.1\r\n"),
        "writes must never use Core's partial-acceptance default: {}", exchange.request
    );
    assert!(
        exchange
            .request
            .ends_with("\r\n\r\ncpu value=1i 1\ncpu value=2i 2"),
        "the complete write body must be retained"
    );
    Ok(())
}

#[test]
fn rejected_write_preserves_typed_backend_failure() -> Result<(), TestError> {
    let exchange = write_exchange("400 Bad Request", "invalid line")?;
    assert!(
        matches!(exchange.result, Err(InfluxError::Status { status: 400, ref message }) if message == "invalid line"),
        "a refused write must return its typed backend status: {:?}",
        exchange.result
    );
    Ok(())
}
