//! DNS-SD publication for scanner discovery.
//!
//! Windows and the iOS Scan app find the scanner from a `_uscan._tcp`
//! announcement, and avahi-daemon owns port 5353 on the box, so a daemon that
//! wants to be found has to publish *through* Avahi rather than answer mDNS
//! itself. Upstream makes the same choice: `zeroconf/` on Linux is
//! `mdnspublisher-avahi.cpp` and nothing else — no responder, no packet
//! assembly. `_uscans._tcp` (the TLS variant) is only used with
//! `--announce-secure=true`, which the box does not set, and a phone never
//! offered it; `secure` below keeps the door open for it.
//!
//! The parts of the avahi branch worth copying, from `mdnspublisher-avahi.cpp`:
//! a threaded poll object, one entry group per service, `add_service` then
//! `commit` then a separate `update_service_txt_strlst` for the TXT (the
//! five-argument form is not used), `AVAHI_CLIENT_NO_FAIL` so a daemon started
//! before the network is up still comes up, and `AVAHI_ERR_COLLISION` handled by
//! renaming with `avahi_alternative_service_name` and re-announcing — a collision
//! means something else on the LAN already answers for this scanner, which while
//! both daemons run means the C++ one. Losing the broker frees the entry groups
//! with the client, so the reconnect path rebuilds the client and re-announces
//! everything.
//!
//! Two departures. Upstream guards every call with a lock on the threaded poll;
//! here all avahi calls live on one thread behind a channel, so there is nothing
//! to contend for. And upstream rebuilds the *whole daemon* when an address
//! changes (see the reload note in DEPLOY.md); publication should follow the
//! device list alone, since the listener is bound to the wildcard and an IPv6
//! prefix change is not a reason to withdraw a scanner.
//!
//! If `libavahi-client.so.3` cannot be loaded, that is one log line and the
//! daemon serves on its URL anyway: never let discovery be a condition for
//! starting. The trait is what the macOS `dnssd` variant (`DNSServiceRegister` +
//! `TXTRecordSetValue` upstream) would implement against later.

use std::collections::BTreeMap;

/// One advertised scanner service (`_uscan._tcp` or `_uscans._tcp`).
#[derive(Debug, Clone)]
pub struct Service {
    pub instance: String,
    pub secure: bool,
    pub port: u16,
    /// TXT record attributes, e.g. `txtvers`, `vers`, `pdl`, `ty`, `uuid`, `rs`.
    ///
    /// Sorted here where upstream keeps insertion order; the keys and values are
    /// what a client reads, and comparing our announcement against
    /// `avahi-browse -rt _uscan._tcp` sorts both sides. The set, from
    /// `Server::buildMdnsService`, is `txtvers=1`, `vers=2.0`, `pdl`, `ty`,
    /// `note`, `uuid`, `rs`, `cs`, `is`, `duplex`, `adminurl`, `representation`.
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
