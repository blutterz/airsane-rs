//! DNS-SD publication for scanner discovery.
//!
//! Windows and the iOS Scan app find the scanner from a `_uscan._tcp`
//! announcement. Linux publishes through Avahi, which owns port 5353 on the box;
//! macOS publishes through the system Bonjour DNS-SD API. Neither platform
//! answers mDNS itself. Upstream makes the same choice: `zeroconf/` on Linux is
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
//! Three departures. Upstream guards every call with a lock on the threaded poll;
//! here all avahi calls live on one thread behind a channel, so there is nothing to
//! contend for. Upstream answers a collision from inside the callback, which
//! re-announces an entry while avahi is still in the call that reported it and leaves
//! the group a failed `commit` still owns to nobody in particular; here the callback
//! only says what happened and the loop acts on it, which is what keeps one owner for
//! every group. And upstream rebuilds the *whole daemon* when an address changes (see
//! the reload note in DEPLOY.md); publication should follow the device list alone,
//! since the listener is bound to the wildcard and an IPv6 prefix change is not a
//! reason to withdraw a scanner.
//!
//! If the platform publisher cannot be loaded, that is one log line and the
//! daemon serves on its URL anyway: never let discovery be a condition for
//! starting.

use std::collections::BTreeMap;

/// One advertised scanner service (`_uscan._tcp` or `_uscans._tcp`).
#[derive(Debug, Clone, PartialEq, Eq)]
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

impl Service {
    /// The service type a `_uscan` record is published under. The TLS variant is
    /// what `--announce-secure=true` asks for and what no client on this LAN has
    /// ever been seen to use.
    pub fn service_type(&self) -> &'static str {
        if self.secure {
            "_uscans._tcp"
        } else {
            "_uscan._tcp"
        }
    }

    /// A TXT string is limited to 255 bytes, and avahi splits a longer value into
    /// more than one string rather than refusing it. `adminurl` and
    /// `representation` are the only pairs that can get near it, and a client that
    /// cannot reassemble them is worse off than one that never saw the key.
    pub fn over_long(&self) -> Vec<&str> {
        self.txt
            .iter()
            .filter(|(_, value)| value.len() > 255)
            .map(|(key, _)| key.as_str())
            .collect()
    }
}

/// The pairs as they reach avahi: an empty key names nothing, so upstream's
/// `setTxt` refuses it and so do we.
pub fn txt_pairs(service: &Service) -> impl Iterator<Item = (&String, &String)> {
    service.txt.iter().filter(|(key, _)| !key.is_empty())
}

#[cfg(target_os = "linux")]
pub mod avahi;

#[cfg(target_os = "linux")]
pub use avahi::AvahiPublisher;

#[cfg(target_os = "macos")]
mod dns_sd;

#[cfg(target_os = "macos")]
pub use dns_sd::BonjourPublisher;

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

#[cfg(test)]
mod tests {
    use super::{txt_pairs, Service};
    // The trait is only called by the Linux publisher test.
    #[cfg(target_os = "linux")]
    use super::Publisher;
    use std::collections::BTreeMap;

    fn service(keys: &[(&str, &str)]) -> Service {
        Service {
            instance: "EPSON L3210 Series:003:004".to_string(),
            secure: false,
            port: 8091,
            txt: keys
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
        }
    }

    #[test]
    fn only_the_secure_variant_is_uscans() {
        let mut plain = service(&[("txtvers", "1")]);
        assert_eq!(plain.service_type(), "_uscan._tcp");
        plain.secure = true;
        assert_eq!(plain.service_type(), "_uscans._tcp");
    }

    #[test]
    fn an_empty_key_names_nothing() {
        let named = service(&[("", "x"), ("ty", "EPSON")]);
        let keys: Vec<String> = txt_pairs(&named).map(|(key, _)| key.clone()).collect();
        assert_eq!(keys, ["ty"]);
    }

    #[test]
    fn a_txt_string_over_255_bytes_is_reported() {
        let long = "u".repeat(256);
        assert_eq!(
            service(&[("adminurl", &long), ("rs", "eSCL")]).over_long(),
            vec!["adminurl"]
        );
        assert!(service(&[("rs", "eSCL")]).over_long().is_empty());
    }

    /// What a box without avahi has to answer with: an error the caller can print,
    /// not a failed start.
    #[test]
    #[cfg(target_os = "linux")]
    fn the_publisher_starts_or_says_why_not() {
        match super::AvahiPublisher::new() {
            Ok(_) => {}
            Err(why) => assert!(
                why.contains("libavahi-client"),
                "the reason has to name the library: {why}"
            ),
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn the_bonjour_publisher_starts_without_registering_services() {
        super::BonjourPublisher::new().expect("the system DNS-SD library is available");
    }

    /// Nothing here publishes a service. On the build box avahi-daemon is live, and
    /// a `_uscan._tcp` record — even one withdrawn a moment later — is a scanner
    /// appearing on every phone in the house, which is the one thing this daemon is
    /// not allowed to do while the C++ one still owns the broadcast. Publication is
    /// checked by hand, with `--mdns-announce=true` against `avahi-browse`.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_service_needs_a_name_and_a_withdraw_needs_nothing() {
        let Ok(mut publisher) = super::AvahiPublisher::new() else {
            return;
        };
        let mut unnamed = service(&[]);
        unnamed.instance = String::new();
        assert!(publisher.publish(unnamed).is_err());
        // Withdrawing what was never announced is not an error: a reload that lost
        // a device asks for it twice.
        assert!(publisher.withdraw("never announced").is_ok());
    }
}
