//! DNS-SD publication for scanner discovery.
//!
//! The trait keeps the avahi-specific implementation (Linux) separate from the
//! macOS `dnssd` variant, which is intentionally a stub for now.

use std::collections::BTreeMap;

/// One advertised scanner service (`_uscan._tcp` or `_uscans._tcp`).
#[derive(Debug, Clone)]
pub struct Service {
    pub instance: String,
    pub secure: bool,
    pub port: u16,
    /// TXT record attributes, e.g. `txtvers`, `vers`, `pdl`, `ty`, `uuid`, `rs`.
    pub txt: BTreeMap<String, String>,
}

pub trait Publisher: Send {
    fn publish(&mut self, service: Service) -> Result<(), String>;
    fn withdraw(&mut self, instance: &str) -> Result<(), String>;
}

/// Does nothing; used when `mdns-announce=false` or on an unsupported platform.
#[derive(Default)]
pub struct NullPublisher;

impl Publisher for NullPublisher {
    fn publish(&mut self, _service: Service) -> Result<(), String> {
        Ok(())
    }
    fn withdraw(&mut self, _instance: &str) -> Result<(), String> {
        Ok(())
    }
}
