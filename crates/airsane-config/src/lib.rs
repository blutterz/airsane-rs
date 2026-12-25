//! How the daemon is told what to do: the `--name=value` command line, the
//! per-device options file, the device ignore list, and the access control list.
//!
//! All four live here rather than in the binary because they are one interface, and
//! because the comparison that matters is against a running `airsaned` reading the
//! same three files in the same `/etc/airsane`. Upstream has no daemon config file —
//! `airsaned --help` lists every knob there is, and `tests/help-cpp.txt` is that
//! output recorded from the live binary, which `cli`'s tests compare against
//! verbatim.
//!
//! Three places where this deliberately does not repeat an upstream weakness:
//!
//! *   A boolean flag is `true` or `false`. Upstream compares the text with
//!     `"true"`, so `--hotplug=1` silently disables hotplug.
//! *   A number is the whole string. Upstream reads it with `std::istringstream`,
//!     which stops at the first non-digit, so `--listen-port=8090x` listens on 8090.
//! *   A pattern that cannot be compiled is reported and skipped. Upstream lets
//!     `std::regex_error` escape from `ignore.conf` parsing, which ends the daemon —
//!     one of the ways a typo in a config file becomes a scanner that is offline.

pub mod access;
pub mod cli;
pub mod ignore;
pub mod options_file;

pub use access::{AccessFile, LoadError, Network, Unusable};
pub use cli::{
    parse, table, Defaults, Failure, Hostname, Options, DEFAULT_ACCESS_FILE, DEFAULT_IGNORE_LIST,
    DEFAULT_OPTIONS_FILE, DEFAULT_PORT,
};
pub use ignore::IgnoreList;
pub use options_file::{OptionsFile, ScannerOptions};

/// Upstream's defaults, which a job's lifetime is measured against.
pub const DEFAULT_JOB_TIMEOUT_SECS: u64 = 120;
pub const DEFAULT_PURGE_INTERVAL_SECS: u64 = 5;
