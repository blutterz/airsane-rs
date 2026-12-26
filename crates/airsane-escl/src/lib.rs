//! eSCL document types and the HTTP surface that serves them.
//!
//! The wire format is the contract: iOS and the `sane-airscan` backend parse
//! these documents literally, so field names, namespaces and CRLF line endings
//! have to match what the C++ daemon emits.

pub mod form;
pub mod http;
pub mod job;
pub mod page;
pub mod scan;
pub mod scanner;
pub mod server;
pub mod uuid;
pub mod xml;

pub use http::{Conn, Request, Response};
pub use scanner::{Model, Scanner};
pub use server::{Config, Gate, ReloadReason, Server, Stop, Swap, SIDE_BY_SIDE_PORT};
pub use uuid::hostname;
