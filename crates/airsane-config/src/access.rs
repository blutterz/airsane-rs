//! `access.conf`: who may connect, by address.
//!
//! There is no authentication in this design and no username; the peer address is
//! the whole identity, and a refused client has its socket closed without so much as
//! an HTTP status. That is worth knowing before the first rule is written: a mistake
//! in this file does not produce a login prompt, it produces a scanner that answers
//! nothing at all.
//!
//! Rules are evaluated in file order and the first match decides. When nothing
//! matches, the client is refused — with one exception, which is why the shipped file
//! can be all comments: a file that yields no rules at all allows everyone.

use std::io;
use std::net::IpAddr;
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;

#[cfg(target_os = "macos")]
#[repr(C)]
struct IfAddrs {
    next: *mut IfAddrs,
    name: *mut std::ffi::c_char,
    flags: std::os::raw::c_uint,
    address: *mut SockAddr,
    netmask: *mut SockAddr,
    destination: *mut SockAddr,
    data: *mut std::ffi::c_void,
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct SockAddr {
    length: u8,
    family: u8,
    data: [u8; 14],
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct SockAddrIn {
    length: u8,
    family: u8,
    port: u16,
    address: u32,
    zero: [u8; 8],
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct SockAddrIn6 {
    length: u8,
    family: u8,
    port: u16,
    flow_info: u32,
    address: [u8; 16],
    scope_id: u32,
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn getifaddrs(addresses: *mut *mut IfAddrs) -> i32;
    fn freeifaddrs(addresses: *mut IfAddrs);
}

#[cfg(target_os = "macos")]
struct IfAddrsGuard(*mut IfAddrs);

#[cfg(target_os = "macos")]
impl Drop for IfAddrsGuard {
    fn drop(&mut self) {
        unsafe { freeifaddrs(self.0) };
    }
}

/// An address range one rule talks about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    address: IpAddr,
    bits: u8,
    /// The interface it belongs to, where the source says. Used to answer
    /// `local on eth0` and nothing else.
    interface: Option<String>,
}

impl Network {
    /// A range wider than its own family does not exist; `None` lets the caller say
    /// so about the line that asked for it.
    fn new(address: IpAddr, bits: u8, interface: Option<String>) -> Option<Network> {
        let width = match address {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        (bits <= width).then_some(Network {
            address,
            bits,
            interface,
        })
    }

    /// Whether the range covers an address, per family: a `192.168.1.0/24` rule says
    /// nothing about an IPv6 peer, which is what lets the same file serve a dual-stack
    /// box.
    fn covers(&self, peer: IpAddr) -> bool {
        let (network, host, width) = match (self.address, peer) {
            (IpAddr::V4(network), IpAddr::V4(host)) => (
                u128::from(u32::from(network)),
                u128::from(u32::from(host)),
                32,
            ),
            (IpAddr::V6(network), IpAddr::V6(host)) => {
                (u128::from(network), u128::from(host), 128)
            }
            _ => return false,
        };
        // `::/0` and `0.0.0.0/0` name the whole family, which is why they are the
        // lines someone writes when they mean everyone. The v6 case is also the one
        // that must not be computed: `width - 0` is 128, and shifting a `u128` by its
        // own width leaves nothing defined to compare.
        if self.bits == 0 {
            return true;
        }
        let shift = width - u32::from(self.bits);
        (network >> shift) == (host >> shift)
    }
}

/// A dual-stack listener reports an IPv4 client as an IPv6 address in the
/// `::ffff:0:0/96` range. The file is written by family — `allow 192.168.1.0/24`
/// is what someone types for the LAN, and `fe80::/10` upstream ships as a v6
/// example — so the mapping is undone before the rules are read, or every v4
/// client on the box is judged by its v6 rules and nothing matches it.
fn family(peer: IpAddr) -> IpAddr {
    match peer {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        other => other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Allow,
    Deny,
}

#[derive(Debug, Clone)]
struct Rule {
    /// What the line said, for the log line that explains a refusal.
    text: String,
    action: Action,
    networks: Vec<Network>,
    /// Whether the line's meaning depends on which networks this box happens to be on,
    /// which is the whole of what [`AccessFile::uses_local`] answers.
    local: bool,
}

/// The parsed file.
#[derive(Debug, Clone, Default)]
pub struct AccessFile {
    rules: Vec<Rule>,
}

/// A file that would change nothing if it were honoured, which is more dangerous than
/// a file that fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unusable(pub String);

/// Why the access file could not be used at all. The two cases want different words
/// in a log: one is a permission problem the operator can fix, the other is a line
/// they wrote.
#[derive(Debug)]
pub enum LoadError {
    Io(io::Error),
    Unusable(String),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Io(e) => write!(f, "{e}"),
            LoadError::Unusable(reason) => write!(f, "{reason}"),
        }
    }
}

impl AccessFile {
    /// Read the file. A file that is not there allows everything: that is what an
    /// empty list means, and the default path is created by nothing.
    ///
    /// A file that is there with a broken line is `Err(Unusable)`, and the daemon has
    /// to refuse to start on that. Upstream exits for it (`server.cpp:343-347`), for
    /// the same reason — a line that was walked past is a door left open by whoever
    /// typed the line, not by whoever read it.
    pub fn load(path: &Path) -> Result<AccessFile, LoadError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(AccessFile::default()),
            Err(e) => return Err(LoadError::Io(e)),
        };
        parse(&text, &local_networks()).map_err(|Unusable(reason)| LoadError::Unusable(reason))
    }

    /// Whether a client at this address may be served.
    pub fn is_allowed(&self, peer: IpAddr) -> bool {
        if self.rules.is_empty() {
            return true;
        }
        // First match, not most specific: a rule about one host in front of a rule
        // about its network has to be able to win, which is how an exception is
        // written in this file at all.
        self.matches(peer).is_some_and(|rule| rule.action == Action::Allow)
    }

    /// Whether the file says nothing about anybody, which is what makes a missing or
    /// all-comment file safe to start with.
    pub fn allows_everyone(&self) -> bool {
        self.rules.is_empty()
    }

    /// Whether some rule's reach is this box's own addresses, which is all a watcher needs
    /// in order to know whether an address moving is its business.
    ///
    /// A file of written-out prefixes — `allow 192.168.1.0/24` — says nothing about where
    /// the box is, so a new prefix on it changes nobody the file answers for, and reloading
    /// after every router advertisement would be a reload for nothing.
    pub fn uses_local(&self) -> bool {
        self.rules.iter().any(|rule| rule.local)
    }

    /// The line that decided, for the log.
    pub fn matched(&self, peer: IpAddr) -> Option<&str> {
        self.matches(peer).map(|rule| rule.text.as_str())
    }

    fn matches(&self, peer: IpAddr) -> Option<&Rule> {
        let peer = family(peer);
        self.rules
            .iter()
            .find(|rule| rule.networks.iter().any(|net| net.covers(peer)))
    }
}

/// Parse the file against a given list of the box's own networks, so that the rules
/// can be tested without depending on where the test happens to run.
pub fn parse(text: &str, local: &[Network]) -> Result<AccessFile, Unusable> {
    let mut rules = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match rule(line, local) {
            Ok(rule) => rules.push(rule),
            Err(message) => return Err(Unusable(message)),
        }
    }
    Ok(AccessFile { rules })
}

fn rule(line: &str, local: &[Network]) -> Result<Rule, String> {
    let (head, rest) = match line.split_once(char::is_whitespace) {
        Some((head, rest)) => (head, rest.trim()),
        None => return Err(format!("{line}: expected allow or deny and an address")),
    };
    let action = match head.to_ascii_lowercase().as_str() {
        "allow" => Action::Allow,
        "deny" => Action::Deny,
        other => return Err(format!("{other}: expected allow or deny")),
    };

    let (networks, local) = match rest.strip_prefix("local on") {
        Some(interface) => (expand(interface.trim(), local)?, true),
        None => (vec![one(rest)?], false),
    };
    Ok(Rule {
        text: line.to_string(),
        action,
        networks,
        local,
    })
}

/// One `<address>[/<bits>]`, which without a length is the one host it names.
fn one(text: &str) -> Result<Network, String> {
    let (address, bits) = match text.split_once('/') {
        Some((address, bits)) => (
            address
                .parse::<IpAddr>()
                .map_err(|_| format!("{address}: not an IP address"))?,
            bits.parse::<u8>()
                .map_err(|_| format!("{bits}: not a prefix length"))?,
        ),
        None => (
            text.parse::<IpAddr>()
                .map_err(|_| format!("{text}: not an IP address"))?,
            if text.contains(':') { 128 } else { 32 },
        ),
    };
    Network::new(address, bits, None).ok_or_else(|| {
        format!("{text}: a /{bits} range is wider than the address family")
    })
}

/// `local on <interface>`: the networks of one interface, or of every one of them
/// for `*`. An interface that yields nothing is an error, which is upstream's too
/// (accessfile.cpp:183-187) — a rule that can never match is read as a deny by the
/// person who wrote it and as nothing at all by the machine, and the two have to be
/// the same.
fn expand(interface: &str, local: &[Network]) -> Result<Vec<Network>, String> {
    if local.is_empty() {
        return Err(format!(
            "local on {interface}: this box's own networks could not be read"
        ));
    }
    // `--interface=` arrives as the empty name, and means every one as much as `*`.
    let found: Vec<Network> = if interface.is_empty() || interface == "*" {
        local.to_vec()
    } else {
        local
            .iter()
            .filter(|net| net.interface.as_deref() == Some(interface))
            .cloned()
            .collect()
    };
    if found.is_empty() {
        return Err(format!(
            "local on {interface}: the box has no address on such an interface"
        ));
    }
    Ok(found)
}

/// The box's own networks, which is all `local on` can mean.
///
/// Upstream takes these from `getifaddrs`, address and netmask per interface. Reading
/// them from the route tables costs no unsafe and no dependency, and reports the prefixes
/// the kernel is actually using — a prefix withdrawn along with its address is gone from
/// this list. What that buys is bounded, though, and the bound is when this is called: a
/// parsed `Rule` holds the prefixes as numbers, so a router handing out a new one leaves
/// the file behind until somebody reads it again. [`signature`] is what says when.
#[cfg(target_os = "linux")]
fn local_networks() -> Vec<Network> {
    let mut out = Vec::new();
    if let Ok(text) = std::fs::read_to_string("/proc/net/route") {
        out.extend(ipv4_routes(&text));
    }
    if let Ok(text) = std::fs::read_to_string("/proc/net/ipv6_route") {
        out.extend(ipv6_routes(&text));
    }
    loopback(&mut out);
    out
}

/// The loopback networks, which the IPv4 route file never shows.
///
/// Upstream builds its list from `getifaddrs`, where `lo` is an interface like any
/// other and carries `127.0.0.0/8` and `::1/128`. `/proc/net/route` is the *main*
/// table, and Linux keeps loopback routes in the `local` table with no proc file of
/// its own, so without this the very file upstream ships — `allow local on *` —
/// refuses the client sitting on the box: the web page of the daemon itself, a local
/// `curl`, the scanservjs bridge. The two addresses are what the kernel gives `lo`
/// whenever it exists, which is the only thing here that cannot be read from `/proc`;
/// `/proc/net/dev` says whether the interface is there at all.
#[cfg(target_os = "linux")]
fn loopback(existing: &mut Vec<Network>) {
    let Ok(text) = std::fs::read_to_string("/proc/net/dev") else {
        return;
    };
    if !text.lines().any(|line| line.trim_start().starts_with("lo:")) {
        return;
    }
    for network in [
        Network {
            address: IpAddr::V4(Ipv4Addr::new(127, 0, 0, 0)),
            bits: 8,
            interface: Some("lo".to_string()),
        },
        Network {
            address: IpAddr::V6(Ipv6Addr::LOCALHOST),
            bits: 128,
            interface: Some("lo".to_string()),
        },
    ] {
        let seen = existing.iter().any(|seen| {
            seen.address == network.address
                && seen.bits == network.bits
                && seen.interface == network.interface
        });
        if !seen {
            existing.push(network);
        }
    }
}

#[cfg(target_os = "macos")]
fn local_networks() -> Vec<Network> {
    let mut addresses = std::ptr::null_mut();
    if unsafe { getifaddrs(&mut addresses) } != 0 || addresses.is_null() {
        return Vec::new();
    }
    let _guard = IfAddrsGuard(addresses);
    let mut networks = Vec::new();
    let mut current = addresses;
    while !current.is_null() {
        let entry = unsafe { &*current };
        if !entry.address.is_null() && !entry.netmask.is_null() && !entry.name.is_null() {
            let family = unsafe { (*entry.address).family };
            let (address, mask) = match family {
                2 => {
                    let address = unsafe { &*(entry.address.cast::<SockAddrIn>()) };
                    let mask = unsafe { &*(entry.netmask.cast::<SockAddrIn>()) };
                    (
                        IpAddr::V4(Ipv4Addr::from(address.address.to_ne_bytes())),
                        mask.address.to_ne_bytes().to_vec(),
                    )
                }
                30 => {
                    let address = unsafe { &*(entry.address.cast::<SockAddrIn6>()) };
                    let mask = unsafe { &*(entry.netmask.cast::<SockAddrIn6>()) };
                    (
                        IpAddr::V6(Ipv6Addr::from(address.address)),
                        mask.address.to_vec(),
                    )
                }
                _ => {
                    current = entry.next;
                    continue;
                }
            };
            let interface = unsafe { std::ffi::CStr::from_ptr(entry.name) }
                .to_string_lossy()
                .into_owned();
            if !address.is_unspecified() && !address.is_multicast() {
                if let Some(bits) = mask_prefix(&mask) {
                    if let Some(network) = Network::new(address, bits, Some(interface)) {
                        networks.push(network);
                    }
                }
            }
        }
        current = entry.next;
    }
    networks
}

#[cfg(target_os = "macos")]
fn mask_prefix(mask: &[u8]) -> Option<u8> {
    let mut bits = 0;
    let mut zero_seen = false;
    for byte in mask {
        for shift in (0..8).rev() {
            if byte & (1 << shift) != 0 {
                if zero_seen {
                    return None;
                }
                bits += 1;
            } else {
                zero_seen = true;
            }
        }
    }
    Some(bits)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn local_networks() -> Vec<Network> {
    // Where there is no `/proc/net`, a file that uses `local on` is refused at
    // startup. A platform that cannot say which networks are its own has no business
    // deciding which clients are on them.
    Vec::new()
}

/// A number that moves when one of this box's own prefixes does, and not otherwise.
///
/// The watcher that reloads the rules after an address change would rather be told by the
/// kernel, but a box can refuse the bind it needs to, and then this is what it compares
/// instead — a read of two small files a quarter-second apart is cheaper than the reload it
/// exists to avoid. Compared over the *parsed* prefixes rather than the bytes of the route
/// tables, because those files carry `Use`, `Metric` and `RefCnt` columns that move while
/// every address on the box stays exactly where it was, and a watcher that read them would
/// reload once per packet counted.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn signature() -> u64 {
    digest(&local_networks())
}

/// Nothing on this platform can be read, so nothing can be seen to change: a watcher
/// falling back to polling here stops asking rather than reloading on a constant.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn signature() -> u64 {
    0
}

/// Order-independent digest of a prefix list. Two interfaces carrying the same prefix are
/// two facts, so the interface is part of what is hashed.
///
/// Where there is no route table to signature, only the test that shows counted columns are
/// not a moved address has a use for it.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn digest(networks: &[Network]) -> u64 {
    use std::collections::BTreeSet;
    use std::hash::Hasher;
    let lines: BTreeSet<String> = networks
        .iter()
        .map(|net| {
            format!(
                "{}/{}/{}",
                net.address,
                net.bits,
                net.interface.as_deref().unwrap_or("-")
            )
        })
        .collect();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for line in lines {
        hasher.write(line.as_bytes());
        hasher.write_u8(0);
    }
    hasher.finish()
}

/// The route-table readers below are `local_networks`'s helpers, and so are gated with
/// it; each takes a file's text rather than the file, which is what lets them be tested
/// on a box with no `/proc/net`.
///
/// `/proc/net/route` prints an address as the little-endian word of its octets, so
/// `0001A8C0` is 192.168.1.0 and `00FFFFFF` is 255.255.255.0. Destination is field 1
/// and mask field 7 of a route line.
#[cfg(any(target_os = "linux", test))]
fn word(text: &str) -> Option<[u8; 4]> {
    Some(u32::from_str_radix(text, 16).ok()?.to_le_bytes())
}

/// The connected IPv4 prefixes. A `/0` is a route out rather than a network the box
/// is on, and counting it would let any client on the Internet call itself local.
#[cfg(any(target_os = "linux", test))]
fn ipv4_routes(text: &str) -> Vec<Network> {
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 8 {
            continue;
        }
        let (Some(dest), Some(mask)) = (word(fields[1]), word(fields[7])) else {
            continue;
        };
        // The octets come out in the order they are written, so the width of the
        // prefix is the run of ones at the front of them.
        let bits = u32::from_be_bytes(mask).leading_ones() as u8;
        if bits == 0 {
            continue;
        }
        out.push(Network {
            address: IpAddr::V4(Ipv4Addr::from(dest)),
            bits,
            interface: Some(fields[0].to_string()),
        });
    }
    out
}

/// IPv6 prefixes, where each address is 32 hex digits and its length follows in hex:
/// `…0000 40` is a /64 and `… 80` is a /128. The interface name is the last field.
///
/// A /128 is kept: on Linux that is what an interface address looks like once it has
/// left the router, and `::1` is as local as `127.0.0.1`. What is dropped is the
/// multicast group range — `ff00::/8` is in every IPv6 route table and names no host
/// that can connect to us — and the duplicates a table accumulates once a route is
/// held by both the interface and the local table.
#[cfg(any(target_os = "linux", test))]
fn ipv6_routes(text: &str) -> Vec<Network> {
    let mut out: Vec<Network> = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 2 || fields[0].len() != 32 || fields[1].len() != 2 {
            continue;
        }
        let Ok(address) = u128::from_str_radix(fields[0], 16) else {
            continue;
        };
        let Ok(bits) = u8::from_str_radix(fields[1], 16) else {
            continue;
        };
        let Some(interface) = fields.last() else {
            continue;
        };
        if bits == 0 || address == 0 {
            continue;
        }
        let network = Network {
            address: IpAddr::V6(Ipv6Addr::from(address)),
            bits,
            interface: Some((*interface).to_string()),
        };
        // Multicast: the first octet is `ff`. A group is not a network a client
        // connects from, and the kernel lists one for every group it has joined.
        if address >> 120 == 0xff {
            continue;
        }
        // Same prefix on the same interface, from the local table and the main one.
        if !out.iter().any(|seen| {
            seen.address == network.address
                && seen.bits == network.bits
                && seen.interface == network.interface
        }) {
            out.push(network);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A box with one IPv4 LAN, one dynamic IPv6 prefix, a link-local, and a default
    /// route out.
    fn local() -> Vec<Network> {
        vec![
            Network {
                address: net("192.168.1.0"),
                bits: 24,
                interface: Some("wlan0".into()),
            },
            Network {
                address: net("240e:3a8:6619:d6d0::"),
                bits: 64,
                interface: Some("wlan0".into()),
            },
            Network {
                address: net("fe80::"),
                bits: 64,
                interface: Some("wlan0".into()),
            },
            Network {
                address: net("127.0.0.0"),
                bits: 8,
                interface: Some("lo".into()),
            },
        ]
    }

    fn net(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn allow(text: &str) -> AccessFile {
        parse(text, &local()).expect("usable")
    }

    /// The live `/etc/airsane/access.conf`, minus its comments.
    const SHIPPED: &str = "\
# Configure access to the AirSane server by IP address.
# If this file is empty, access is allowed from anywhere.
allow local on *

# This rule will match a single client address:
# allow 192.168.1.50

# These rules will match a range of client addresses:
# allow 192.168.0.0/16
# allow fe80::/10
";

    #[test]
    fn the_shipped_file_allows_the_lan_and_nothing_else() {
        let file = allow(SHIPPED);
        assert_eq!(file.rules.len(), 1);
        assert!(file.is_allowed(net("192.168.1.50")));
        assert!(file.is_allowed(net("240e:3a8:6619:d6d0:0:0:0:1")));
        assert!(file.is_allowed(net("fe80::1")));
        assert!(file.is_allowed(net("127.0.0.1")));
        // Not on any of this box's networks.
        assert!(!file.is_allowed(net("203.0.113.9")));
        assert!(!file.is_allowed(net("240e:3a8:6619:d6e0::1")));
    }

    #[test]
    fn nothing_in_the_file_means_everybody() {
        assert!(parse("", &local()).unwrap().allows_everyone());
        assert!(parse("# only a comment\n", &local()).unwrap().allows_everyone());
        assert!(parse("# only a comment\n", &local())
            .unwrap()
            .is_allowed(net("203.0.113.9")));
    }

    #[test]
    fn one_rule_ends_the_free_for_all() {
        let file = allow("allow 192.168.1.50");
        assert!(!file.allows_everyone());
        assert!(file.is_allowed(net("192.168.1.50")));
        // No match is a deny, not a default allow.
        assert!(!file.is_allowed(net("192.168.1.51")));
        assert!(!file.is_allowed(net("fe80::1")));
    }

    #[test]
    fn first_match_wins() {
        let file = allow("deny 192.168.1.50\nallow 192.168.1.0/24");
        assert!(!file.is_allowed(net("192.168.1.50")));
        assert!(file.is_allowed(net("192.168.1.51")));
        assert_eq!(file.matched(net("192.168.1.50")).unwrap(), "deny 192.168.1.50");
        assert_eq!(file.matched(net("10.0.0.1")), None);
    }

    /// The one the box handed out afterwards.
    fn moved() -> Vec<Network> {
        vec![
            Network {
                address: net("192.168.2.0"),
                bits: 24,
                interface: Some("wlan0".into()),
            },
            Network {
                address: net("fd00:26::"),
                bits: 64,
                interface: Some("wlan0".into()),
            },
            Network {
                address: net("fe80::"),
                bits: 64,
                interface: Some("wlan0".into()),
            },
            Network {
                address: net("127.0.0.0"),
                bits: 8,
                interface: Some("lo".into()),
            },
        ]
    }

    /// The bug this file was written around: the shipped rule means "wherever this box
    /// is", and a parse freezes the answer. Measured on the box as a client at
    /// `fd00:26::1` — an address that existed, and was refused with `no rule covers this
    /// address` because the file had been read while the prefix did not. Re-reading the
    /// file against the live route tables is the whole of the fix, which is why the same
    /// client that was refused is allowed after it and the old LAN is not.
    #[test]
    fn a_file_read_again_after_the_prefix_moves_answers_for_the_new_prefix() {
        let before = allow(SHIPPED);
        assert!(before.is_allowed(net("192.168.1.50")));
        assert!(!before.is_allowed(net("fd00:26::1")));

        let after = parse(SHIPPED, &moved()).expect("the same file, read later");
        assert!(
            after.is_allowed(net("fd00:26::1")),
            "the box is on the new prefix, so `local on *` covers it"
        );
        assert!(after.is_allowed(net("192.168.2.9")));
        assert!(
            !after.is_allowed(net("192.168.1.50")),
            "and the prefix that left stops covering the client that stayed on it"
        );
    }

    #[test]
    fn only_a_local_on_line_makes_an_address_change_interesting() {
        assert!(allow(SHIPPED).uses_local());
        assert!(allow("allow local on wlan0").uses_local());
        // Written-out numbers are the operator's own words about the LAN; the box moving
        // does not change what they mean, so a reload would only be work.
        assert!(!allow("allow 192.168.1.0/24\nallow fd00::/8").uses_local());
        assert!(!parse("# nothing but a comment\n", &local()).unwrap().uses_local());
        assert!(!AccessFile::default().uses_local());
    }

    /// The polled fallback reads the route files, and those files count packets. A digest
    /// of their bytes would call a counted packet a changed network, and the reload that
    /// follows it, on a box whose addresses have not moved at all.
    #[test]
    fn counted_columns_are_not_a_change_of_address() {
        const FIRST: &str = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
wlan0\t0001A8C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0
";
        const COUNTED: &str = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
wlan0\t0001A8C0\t00000000\t0001\t2\t4170\t600\t00FFFFFF\t0\t0\t0
";
        assert_eq!(
            digest(&ipv4_routes(FIRST)),
            digest(&ipv4_routes(COUNTED)),
            "the same prefix, counted differently"
        );

        const MOVED: &str = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
wlan0\t0002A8C0\t00000000\t0001\t2\t4170\t600\t00FFFFFF\t0\t0\t0
";
        assert_ne!(
            digest(&ipv4_routes(FIRST)),
            digest(&ipv4_routes(MOVED)),
            "192.168.1.0 became 192.168.2.0"
        );
        // The order the tables are read in is not a fact either.
        assert_eq!(
            digest(&[net_at("10.0.0.0", 8, "eth0"), net_at("10.1.0.0", 16, "wlan0")]),
            digest(&[net_at("10.1.0.0", 16, "wlan0"), net_at("10.0.0.0", 8, "eth0")])
        );
        assert_ne!(
            digest(&[net_at("10.0.0.0", 8, "eth0")]),
            digest(&[net_at("10.0.0.0", 8, "wlan0")]),
            "the same prefix arriving on another interface is still a change"
        );

        // The same for the file that storms on this box. Every row of
        // `/proc/net/ipv6_route` carries counted columns, and the row naming the box's own
        // dynamic address is rewritten by the router — a lifetime refresh sends
        // `RTM_NEWADDR` — long before that address moves.
        const V6_FIRST: &str = "\
240e03a86619d6d00aa5c8fffe360d62 80 00000000000000000000000000000000 00 0000000000000000000000000000 00000258 00000000 00000000 00000001    wlan0
240e03a86619d6d00000000000000000 40 00000000000000000000000000000000 00 0000000000000000000000000000 00000258 00000001 00000eab 00000001    wlan0
";
        const V6_COUNTED: &str = "\
240e03a86619d6d00aa5c8fffe360d62 80 00000000000000000000000000000000 00 0000000000000000000000000000 00000258 00000004 000026d2 00000001    wlan0
240e03a86619d6d00000000000000000 40 00000000000000000000000000000000 00 0000000000000000000000000000 00000258 00000001 00001c58 00000001    wlan0
";
        assert_eq!(
            digest(&ipv6_routes(V6_FIRST)),
            digest(&ipv6_routes(V6_COUNTED)),
            "the same address and prefix, counted and flagged differently"
        );
        const V6_MOVED: &str = "\
240e03a86619d6d10aa5c8fffe360d62 80 00000000000000000000000000000000 00 0000000000000000000000000000 00000258 00000000 00000000 00000001    wlan0
240e03a86619d6d00000000000000000 40 00000000000000000000000000000000 00 0000000000000000000000000000 00000258 00000001 00000eab 00000001    wlan0
";
        assert_ne!(
            digest(&ipv6_routes(V6_FIRST)),
            digest(&ipv6_routes(V6_MOVED)),
            "a new slaac address is a change, whatever the columns say"
        );
    }

    fn net_at(address: &str, bits: u8, interface: &str) -> Network {
        Network {
            address: net(address),
            bits,
            interface: Some(interface.to_string()),
        }
    }

    #[test]
    fn a_prefix_is_the_top_bits_of_both_sides() {
        let file = allow("allow 10.0.0.0/8");
        assert!(file.is_allowed(net("10.99.99.99")));
        assert!(!file.is_allowed(net("11.0.0.1")));

        let file = allow("allow fe80::/10");
        assert!(file.is_allowed(net("fe80::1")));
        assert!(file.is_allowed(net("feb0::dead:beef")));
        assert!(!file.is_allowed(net("fec0::1")));
        // A v6 range says nothing about a v4 peer.
        assert!(!file.is_allowed(net("192.168.1.1")));
    }

    #[test]
    fn a_bare_address_is_one_host_of_its_own_family() {
        assert!(allow("allow 10.1.2.3").is_allowed(net("10.1.2.3")));
        assert!(!allow("allow 10.1.2.3").is_allowed(net("10.1.2.4")));
        assert!(allow("allow fd00::5").is_allowed(net("fd00::5")));
        assert!(!allow("allow fd00::5").is_allowed(net("fd00::6")));
        assert!(!allow("allow fd00::5").is_allowed(net("10.1.2.3")));
    }

    /// An explicit wide range still works as "everybody", which is how one writes
    /// that in a file that has other rules in front of it.
    #[test]
    fn a_slash_zero_is_the_whole_family() {
        let file = allow("deny 203.0.113.9\nallow 0.0.0.0/0");
        assert!(file.is_allowed(net("192.168.1.1")));
        assert!(!file.is_allowed(net("203.0.113.9")));
        assert!(!file.is_allowed(net("fe80::1")));
    }

    /// The one a dual-stack socket hands over: `192.168.1.50` arrives as
    /// `::ffff:192.168.1.50`, and a file that allows the LAN has to allow it.
    #[test]
    fn a_v4_client_on_a_v6_socket_is_still_a_v4_client() {
        let mapped = |text: &str| text.parse::<IpAddr>().unwrap();
        let file = allow("deny 0.0.0.0/0\ndeny ::/0");
        assert!(!file.is_allowed(mapped("::ffff:127.0.0.1")));
        assert_eq!(
            file.matched(mapped("::ffff:127.0.0.1")).unwrap(),
            "deny 0.0.0.0/0",
            "the reason named in the log is the rule of the family the client is in"
        );

        let lan = allow("allow local on *");
        assert!(lan.is_allowed(mapped("::ffff:192.168.1.50")));
        assert!(lan.is_allowed(mapped("::ffff:127.0.0.1")));
        assert!(!lan.is_allowed(mapped("::ffff:203.0.113.9")));
        // A genuine v6 peer is still judged by the v6 rules.
        assert!(lan.is_allowed(net("240e:3a8:6619:d6d0::5")));
        // And an address that only exists as v6 is untouched by the unmapping.
        assert!(!allow("allow 0.0.0.0/0").is_allowed(net("::1")));
    }

    #[test]
    fn keywords_are_case_insensitive_and_the_rest_is_not_forgiven() {
        assert!(allow("ALLOW 10.0.0.0/8").is_allowed(net("10.9.9.9")));
        assert!(allow("Deny 10.9.9.9\nAllow 10.0.0.0/8").is_allowed(net("10.0.0.1")));

        assert!(parse("maybe 10.0.0.1", &local())
            .unwrap_err()
            .0
            .contains("expected allow or deny"));
        assert!(parse("allow not-an-address", &local())
            .unwrap_err()
            .0
            .contains("not an IP address"));
        assert!(parse("allow 10.0.0.0/33", &local())
            .unwrap_err()
            .0
            .contains("/33"));
        assert!(parse("allow", &local()).is_err());
        // A v4 address cannot carry a v6 prefix length, and the other way round.
        assert!(parse("allow fe80::/200", &local()).is_err());
    }

    /// The dangerous typo, caught the way upstream catches it: a rule that can never
    /// match makes the file unusable rather than quietly restrictive.
    #[test]
    fn a_local_on_that_matches_nothing_is_refused() {
        assert!(parse("allow local on eth99", &local())
            .unwrap_err()
            .0
            .contains("no address on such an interface"));
        // Where the box's networks could not be read at all, the same is said about
        // that, because the file cannot mean anything there.
        assert!(parse("allow local on *", &[])
            .unwrap_err()
            .0
            .contains("could not be read"));
    }

    #[test]
    fn a_named_interface_narrows_the_local_networks() {
        let file = allow("allow local on lo");
        assert!(file.is_allowed(net("127.0.0.1")));
        assert!(!file.is_allowed(net("192.168.1.50")));
        // `--interface=` is the empty name, and means every interface as `*` does.
        let empty_name = allow("allow local on");
        assert!(empty_name.is_allowed(net("192.168.1.50")));
    }

    /// The route files as this kernel prints them, recorded on the build box. Both
    /// parsers run everywhere, so the formats are checked without depending on where
    /// the test is.
    #[test]
    fn route_files_are_read_as_the_kernel_writes_them() {
        const ROUTE: &str = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0
wlan0\t0001A8C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0
lo\t0000007F\t00000000\t0001\t0\t0\t0\t000000FF\t0\t0\t0
";
        let nets = ipv4_routes(ROUTE);
        assert_eq!(
            nets.iter()
                .map(|n| (n.address.to_string(), n.bits, n.interface.clone()))
                .collect::<Vec<_>>(),
            vec![
                ("192.168.1.0".to_string(), 24, Some("wlan0".to_string())),
                ("127.0.0.0".to_string(), 8, Some("lo".to_string())),
            ],
            "the default route is not a local network"
        );

        const V6: &str = "\
00000000000000000000000000000001 80 00000000000000000000000000000000 00 00000000000000000000000000000000 00000000 00000005 00000183 80200001       lo
00000000000000000000000000000001 80 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000000 00000000 00000001       lo
240e03a86619d6d00aa5c8fffe360d62 80 00000000000000000000000000000000 00 00000000000000000000000000000000 00000000 00000005 000026d2 80200001       lo
240e03a86619d6d00aa5c8fffe360d62 80 00000000000000000000000000000000 00 00000000000000000000000000000000 00000258 00000000 00000000 00000001    wlan0
240e03a86619d6d00000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000258 00000001 00000eab 00000001    wlan0
fe800000000000000aa5c8fffe360d62 80 00000000000000000000000000000000 00 00000000000000000000000000000000 00000000 00000004 0000047a 80200001       lo
fe800000000000000000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000258 00000001 00000001 00000001    wlan0
ff000000000000000000000000000000 08 00000000000000000000000000000000 00 00000000000000000000000000000000 00000100 00000004 000025c2 00000001    wlan0
00000000000000000000000000000000 00 00000000000000000000000000000000 00 fe800000000000000000000000000001 00000258 00000004 00002300 00000003    wlan0
00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 ffffffff 00000001 00000186 00200200       lo
";
        let listed = |nets: &[Network]| -> Vec<String> {
            nets.iter()
                .map(|n| {
                    format!(
                        "{}/{}@{}",
                        n.address,
                        n.bits,
                        n.interface.as_deref().unwrap_or("-")
                    )
                })
                .collect()
        };
        assert_eq!(
            listed(&ipv6_routes(V6)),
            vec![
                // An address of the box is a /128 route here, which is what makes
                // `local on *` cover a client that reaches us over ::1.
                "::1/128@lo",
                // The same address in the local table and the main one, on two
                // interfaces: both are kept, the second copy of one is not.
                "240e:3a8:6619:d6d0:aa5:c8ff:fe36:d62/128@lo",
                "240e:3a8:6619:d6d0:aa5:c8ff:fe36:d62/128@wlan0",
                // The delegated prefix, and the link-local prefix.
                "240e:3a8:6619:d6d0::/64@wlan0",
                "fe80::aa5:c8ff:fe36:d62/128@lo",
                "fe80::/64@wlan0",
            ],
            "no default route, no multicast group, no duplicate"
        );
    }

    /// What the daemon of this box actually has, so a rule written against it can be
    /// tried here first.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_running_box_reports_its_own_networks() {
        let nets = local_networks();
        assert!(!nets.is_empty(), "the route tables should be readable");
        for net in &nets {
            assert!(net.bits > 0, "{net:?} is a route out, not a network");
            assert!(
                !net.address.to_string().starts_with("ff"),
                "{net:?} is a multicast group this box has joined, not a network \
                 a client connects from"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_box_itself_passes_the_file_it_ships() {
        let own = local_networks();
        let file = parse(SHIPPED, &own).expect("the shipped file is usable");
        // The check is against the kernel rather than the fixture above because the
        // answer comes from the route tables, and `127.0.0.0/8` is not in the one
        // `/proc` shows: the local table holds it, and only `getifaddrs` looks there.
        assert!(file.is_allowed(net("127.0.0.1")), "{own:?}");
        assert!(file.is_allowed(net("::1")), "{own:?}");
        assert!(
            !file.is_allowed(net("203.0.113.9")),
            "{own:?} is not a network a stranger is on"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_getifaddrs_supplies_local_networks() {
        let networks = local_networks();
        assert!(!networks.is_empty(), "getifaddrs returned no IP networks");
        assert!(
            networks.iter().any(|network| network.interface.as_deref() == Some("lo0")),
            "loopback must be available to local-on rules: {networks:?}"
        );
        assert!(signature() != 0, "the network signature must include interfaces");
        assert_eq!(signature(), signature(), "a stable interface set hashes equally");
    }

    /// A `/0` is the whole family, which is what someone means by it. The v4 case was
    /// always right and the v6 case was never matched: `width - 0` is 128 there, and a
    /// `u128` shifted by its own width leaves nothing defined to compare, so
    /// `deny ::/0` covered no address while `deny 0.0.0.0/0` covered every one.
    #[test]
    fn a_slash_zero_names_the_whole_family_and_no_other() {
        let open = allow("allow ::/0");
        assert!(open.is_allowed(net("::1")));
        assert!(open.is_allowed(net("240e:3a8:6619:d6d0::1")));
        assert!(
            !open.is_allowed(net("192.168.1.50")),
            "a v6 rule still says nothing about a v4 client"
        );

        let shut = allow("deny 0.0.0.0/0\ndeny ::/0");
        assert_eq!(shut.matched(net("::1")), Some("deny ::/0"));
        assert!(!shut.is_allowed(net("::1")));
        assert_eq!(
            shut.matched(net("::ffff:192.168.1.50")),
            Some("deny 0.0.0.0/0")
        );
    }
}
