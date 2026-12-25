//! The device identifier eSCL clients remember a scanner by.
//!
//! AirSane does not use a real UUIDv5: it folds `std::hash<std::string>` over
//! `/etc/machine-id` plus the stable device name and stamps version 5 onto the
//! result. Reproducing that bit for bit is worth the trouble — a phone that saw
//! the C++ daemon must recognise the same scanner after the switch, or the user
//! gets a second entry in the scanner list.

/// 16 bytes, printed the way `Uuid::print` does: lowercase hex, dashed 8-4-4-4-12.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uuid([u8; 16]);

impl Uuid {
    /// `Uuid(machine_id + stable_name)` — the identity of a scanner.
    pub fn of(name: &str) -> Uuid {
        Uuid::derive(&format!("{}{name}", machine_id()))
    }

    /// `Uuid(scanner_uuid, time, rand)` — the identity of one scan job. Upstream
    /// concatenates the *dashed* scanner UUID with the clock and `rand()`; a
    /// per-process counter mixed in place of `rand()` keeps job URLs unique,
    /// which is all they have to be.
    pub fn job(scanner: &Uuid, seconds: u64, counter: u64) -> Uuid {
        Uuid::derive(&format!("{}{seconds}{counter}", scanner.text()))
    }

    /// `Uuid::initFromString`, transcribed.
    fn derive(input: &str) -> Uuid {
        let mut s = input.as_bytes().to_vec();
        let mut pos = 0;
        while pos < s.len() {
            let hash = hash(&s);
            for (i, b) in hash.iter().enumerate() {
                if pos + i < s.len() {
                    s[pos + i] ^= *b;
                }
            }
            pos += hash.len();
        }
        // Trailing zero bytes are topped up by hashing the grown string again.
        while s.len() < 16 {
            let hash = hash(&s);
            s.extend_from_slice(&hash);
        }
        let mut data = [0u8; 16];
        for (i, b) in s.iter().enumerate() {
            data[i % 16] ^= *b;
        }
        // "Mark the UUID as version 5 (which is closest to our case)."
        data[6] = data[6] & 0x0f | 0x50;
        data[8] = data[8] & 0x3f | 0x80;
        Uuid(data)
    }

    /// The unpunctuated lowercase hex, as `printByteGroup` writes it.
    fn bytes(&self) -> &[u8; 16] {
        &self.0
    }

    pub fn text(&self) -> String {
        let h: String = self.bytes().iter().map(|b| format!("{b:02x}")).collect();
        format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
    }
}

/// `/etc/machine-id`, or the hostname, or nothing — the same fallbacks upstream
/// uses, since the value has to survive a reboot rather than a process restart.
fn machine_id() -> String {
    if let Ok(id) = std::fs::read_to_string("/etc/machine-id") {
        let id = id.trim();
        if !id.is_empty() {
            return id.to_string();
        }
    }
    hostname()
}

#[cfg(unix)]
pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|h| h.trim_end().to_string())
        .unwrap_or_default()
}

#[cfg(windows)]
pub fn hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// libstdc++'s `std::hash<std::string>` on a 32-bit target — MurmurHash2, seed
/// `0xc70f6907`, read back through `union { size_t h; char c[4]; }` so four
/// little-endian bytes per round. Verified against the strings in
/// `scripts/hashprobe.cpp` on the armv7l build box, and against the UUID the
/// C++ daemon there advertises; a 64-bit `size_t` uses a different variant and
/// a wider window, which is why the tests below carry the real vectors rather
/// than a description of the algorithm.
fn hash(bytes: &[u8]) -> [u8; 4] {
    const M: u32 = 0x5bd1_e995;
    const R: u32 = 24;

    let mut h = SEED ^ bytes.len() as u32;
    let mut words = bytes.chunks_exact(4);
    for word in &mut words {
        let mut k = u32::from_le_bytes(word.try_into().unwrap());
        k = k.wrapping_mul(M);
        k ^= k >> R;
        k = k.wrapping_mul(M);
        h = h.wrapping_mul(M);
        h ^= k;
    }

    // The tail is the bytes that did not make a word, packed little-endian:
    // reading them forwards is what makes the result independent of where the
    // string happens to sit in memory.
    let tail = words.remainder();
    if !tail.is_empty() {
        let mut k = 0u32;
        for (i, &b) in tail.iter().enumerate() {
            k |= (b as u32) << (8 * i);
        }
        h ^= k;
        h = h.wrapping_mul(M);
    }

    h ^= h >> 13;
    h = h.wrapping_mul(M);
    h ^= h >> 15;
    h.to_le_bytes()
}

const SEED: u32 = 0xc70f_6907;

#[cfg(test)]
mod tests {
    use super::*;

    /// `std::hash<std::string>` for every prefix of this string, taken from
    /// libstdc++ 9.4 on the armv7l build box (`scripts/hashprobe.cpp`). The
    /// lengths cover all four word-tail cases and both sides of the first block.
    const VECTORS: &[(&str, u32)] = &[
        ("", 3_990_065_800),
        ("k", 3_760_656_076),
        ("kr", 3_603_445_101),
        ("kry", 3_383_546_294),
        ("kryf", 3_323_781_166),
        ("kryfm", 1_537_409_683),
        ("kryfmta", 4_065_284_098),
        ("kryfmtah", 464_312_869),
        ("kryfmtahovcj", 1_242_182_545),
        ("kryfmtahovcjq", 3_331_015_672),
        ("kryfmtahovcjqxelszgn", 3_917_793_579),
        ("kryfmtahovcjqxelszgnubip", 3_688_407_533),
        ("kryfmtahovcjqxelszgnubipwdkryfmt", 475_483_072),
        ("kryfmtahovcjqxelszgnubipwdkryfmtahovcjqx", 1_646_231_365),
    ];

    fn hash32(text: &str) -> u32 {
        u32::from_le_bytes(hash(text.as_bytes()))
    }

    #[test]
    fn the_hash_reproduces_libstdcpp_on_the_build_box() {
        for (text, want) in VECTORS {
            assert_eq!(hash32(text), *want, "{text:?}");
        }
    }

    #[test]
    fn hashing_a_word_and_a_tail_differ() {
        assert_ne!(hash(&[7u8; 4]), hash(&[7u8; 5]));
        assert_ne!(hash(b"a"), hash(b"b"));
    }

    /// The point of the whole module: a phone that saw the C++ daemon has to
    /// recognise the same scanner. `8dc14460-…` is the `scan:UUID` that daemon
    /// serves on the box, with its `/etc/machine-id` and the stable name
    /// `epsonscan2:` + make-and-model + counter.
    #[test]
    fn the_live_daemon_uuid_is_reproduced_from_machine_id_and_stable_name() {
        let name = "348e349a7e3043d0b49429f157aed47aepsonscan2:EPSON L3210 Series:003:002:1";
        assert_eq!(Uuid::derive(name).text(), "8dc14460-bdc0-5805-9ce7-68998da5427d");
    }

    /// Same box, three weeks later, with the printer power-cycled so the USB
    /// device number moved to `003:004`. This is the `uuid=` the daemon
    /// broadcasts for it now, taken from `avahi-browse -r _uscan._tcp` — the
    /// discovery record a client keys a saved scanner on. Reproducing it means a
    /// phone that already added the C++ daemon finds the same device here.
    #[test]
    fn the_current_mdns_broadcast_uuid_is_reproduced() {
        let name = "348e349a7e3043d0b49429f157aed47aepsonscan2:EPSON L3210 Series:003:004:1";
        assert_eq!(Uuid::derive(name).text(), "09be28a5-6afc-53a9-bd27-d0ff8f0a8a0f");
    }

    #[test]
    fn uuids_are_stable_and_grouped_like_upstream() {
        let a = Uuid::derive("epsonscan2:EPSON L3210 Series:1");
        let b = Uuid::derive("epsonscan2:EPSON L3210 Series:1");
        assert_eq!(a, b);
        let text = a.text();
        assert_eq!(text.len(), 36);
        let groups: Vec<usize> = text.split('-').map(str::len).collect();
        assert_eq!(groups, vec![8, 4, 4, 4, 12]);
        // Version 5, variant 1 — exactly the bits AirSane stamps.
        assert_eq!(&text[14..15], "5");
        assert!("89ab".contains(&text[19..20]), "{text}");
    }

    #[test]
    fn a_different_name_is_a_different_scanner() {
        assert_ne!(Uuid::derive("stub:flat").text(), Uuid::derive("stub:adf").text());
    }

    #[test]
    fn a_name_longer_than_one_block_still_fits_sixteen_bytes() {
        let long = format!("net:epsonscan2:{}:esci2:usb:ES022A:4488", "L3210 Series".repeat(4));
        let uuid = Uuid::derive(&long);
        assert_eq!(uuid.text().len(), 36);
        assert_eq!(uuid.bytes().len(), 16);
    }

    #[test]
    fn job_uuids_differ_from_their_scanner_and_from_each_other() {
        let scanner = Uuid::derive("stub:flat");
        let first = Uuid::job(&scanner, 1_700_000_000, 1);
        let second = Uuid::job(&scanner, 1_700_000_000, 2);
        assert_ne!(first.text(), second.text());
        assert_ne!(first.text(), scanner.text());
    }
}
