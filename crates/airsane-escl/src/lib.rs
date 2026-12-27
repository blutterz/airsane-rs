//! eSCL document types and the HTTP surface that serves them.
//!
//! The wire format is the contract: iOS and the `sane-airscan` backend parse
//! these documents literally, so field names, namespaces and CRLF line endings
//! have to match what the C++ daemon emits.

pub mod api;
pub mod client;
pub mod form;
pub mod http;
pub mod i18n;
pub mod job;
pub mod ocr;
pub mod scan;
pub mod scanner;
pub mod server;
pub mod spool;
pub mod status;
pub mod uuid;
pub mod xml;

// The pages' words, read out of `locales/airsane.yml` at compile time. `fallback = "en"` is
// what makes a key that exists in one language only answer in English rather than as its own
// key, and `i18n::tests::every_key_is_said_in_both_languages` is what stops that from being
// invisible.
rust_i18n::i18n!("locales", fallback = "en");

pub use client::Client;
pub use http::{Conn, Request, Response};
pub use scanner::{Model, Scanner};
pub use server::{
    Config, Gate, ReloadReason, Server, Stop, Swap, SPOOL_DIR, UI_DIR, SIDE_BY_SIDE_PORT,
};
pub use uuid::hostname;
