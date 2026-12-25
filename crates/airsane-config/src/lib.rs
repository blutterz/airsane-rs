//! Runtime configuration: the `--name=value` command line, the per-device
//! options file, and the access control list. Parsed in M6.

/// Defaults mirror the C++ AirSane daemon.
pub const DEFAULT_PORT: u16 = 8090;
pub const DEFAULT_JOB_TIMEOUT_SECS: u64 = 120;
pub const DEFAULT_PURGE_INTERVAL_SECS: u64 = 5;
