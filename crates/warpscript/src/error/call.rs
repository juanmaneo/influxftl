// Copyright 2026 The influxftl Authors. Licensed under the Apache License, Version 2.0.
// Derived from Warp 10 (Copyright 2018-2026 SenX S.A.S., Apache-2.0), ported to Rust and modified.

//! The failures of the `CALL` subprocess protocol.

/// A failure while calling an external subprogram.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    /// The CALL directory has not been configured.
    #[error("CALL configuration key 'warpscript.call.directory' not set, CALL disabled.")]
    Disabled,
    /// The program does not exist or cannot be executed.
    #[error("CALL invalid subprogram '{0}'.")]
    InvalidSubprogram(String),
    /// The program name resolves outside the configured directory.
    #[error("CALL invalid subprogram, not in the correct directory.")]
    OutsideDirectory,
    /// The process ended without returning a protocol line.
    #[error("CALL subprogram died unexpectedly.")]
    Died,
    /// The subprogram did not announce its capacity.
    #[error("Subprogram '{path}' did not return its configured capacity.")]
    MissingCapacity {
        /// The executable path.
        path: String,
    },
    /// The subprogram returned an invalid capacity.
    #[error("For input string: \"{0}\"")]
    InvalidCapacity(String),
    /// A message returned by a subprogram, URL-decoded and reported as a WarpScript error.
    #[error("{0}")]
    Reply(String),
    /// A malformed URL escape in a subprogram response.
    #[error("{0}")]
    InvalidEscape(String),
}
