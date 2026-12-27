//! ZIP as a container for pages that are already whole files.
//!
//! A batch of JPEGs has nothing to be poured into: every page is a complete picture, and the one
//! thing several of them can become together is an archive. That is what the other implementation
//! does — `scan-controller.js:99-104` names the output `archive.zip` the moment the pipeline
//! leaves more than one file behind — and a folder of twenty loose pages is not friendlier than
//! one file that opens into them.
//!
//! So this writes the boring half of the format: **stored** members, no deflate. A scan page has
//! just been through a JPEG or PNG encoder, and squeezing those bytes again costs an armv7 core it
//! has no use for and buys nothing on either format. What a reader needs instead is the length and
//! the CRC-32, and both are known before a byte is written because the member is a file already on
//! disk — so each local header is complete, with no data descriptor for a reader to skip.

use std::io::{self, Read, Write};

/// Local file header, the start of a member.
const LOCAL: u32 = 0x0403_4b50;
/// Central directory header, one per member, in the table at the end.
const CENTRAL: u32 = 0x0201_4b50;
/// End of central directory record, which is what a reader finds by looking at the tail.
const END: u32 = 0x0605_4b50;

/// CRC-32 as the format specifies it: the reflected 0xEDB88320 polynomial, the same one a PNG
/// chunk carries ([`crate::png`]), table-driven because this runs over whole pages.
pub fn crc32(bytes: &[u8]) -> u32 {
    update(0, bytes)
}

/// CRC-32 of everything a reader holds, a buffer at a time. [`merge`] wants the digest of a
/// member before its header, and the member is a file the size of a scan — so the count is taken
/// by walking the bytes once rather than by holding them.
pub fn digest<R: Read>(mut source: R) -> io::Result<u32> {
    let mut crc = 0xFFFF_FFFF;
    let mut buf = [0u8; 64 * 1024];
    loop {
        match source.read(&mut buf) {
            Ok(0) => break,
            Ok(got) => crc = update_raw(crc, &buf[..got]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(!crc)
}

const TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// CRC of `bytes` carried on from `crc`, the running value already shifted out.
fn update(crc: u32, bytes: &[u8]) -> u32 {
    !update_raw(!crc, bytes)
}

fn update_raw(mut crc: u32, bytes: &[u8]) -> u32 {
    for byte in bytes {
        crc = TABLE[((crc ^ u32::from(*byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

/// One member of an archive: the name it is stored under, what [`digest`] said about its bytes,
/// and a reader at its first byte.
pub struct Member<'a> {
    pub name: &'a str,
    /// Bytes of `body`, which the header states twice and the table states again.
    pub len: u64,
    pub crc: u32,
    pub body: &'a mut dyn Read,
}

/// Write `members` as one archive, in the order given. Returns how many went in.
///
/// Every member's length is known, so nothing here needs the format's streaming form: a local
/// header with zeroes in it and a descriptor trailing the data. That is also why a caller that
/// cannot state a length has to be refused rather than written — an archive whose table lies about
/// a member opens as one with a hole in it.
pub fn merge<W: Write>(w: W, members: &mut [Member<'_>]) -> io::Result<u32> {
    if members.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "an archive of nothing is not a file anyone opens",
        ));
    }
    let (time, date) = dos_now();
    let mut out = Counted { w, written: 0 };
    let mut table = Vec::with_capacity(members.len());
    for member in members.iter_mut() {
        let size = u32::try_from(member.len).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("'{}' is past the 4 GiB a member of a zip fits", member.name),
            )
        })?;
        let at = out.written;
        out.le32(LOCAL)?;
        out.le16(20)?;
        out.le16(0)?;
        out.le16(0)?;
        out.le16(time)?;
        out.le16(date)?;
        out.le32(member.crc)?;
        out.le32(size)?;
        out.le32(size)?;
        out.le16(name_len(member.name))?;
        out.le16(0)?;
        out.raw(member.name.as_bytes())?;
        copy(&mut out, member.body, size)?;
        table.push(Record {
            at,
            size,
            crc: member.crc,
            name: member.name,
        });
    }

    let start = out.written;
    for record in &table {
        out.le32(CENTRAL)?;
        out.le16(20)?;
        out.le16(20)?;
        out.le16(0)?;
        out.le16(0)?;
        out.le16(time)?;
        out.le16(date)?;
        out.le32(record.crc)?;
        out.le32(record.size)?;
        out.le32(record.size)?;
        out.le16(name_len(record.name))?;
        out.le16(0)?;
        out.le16(0)?;
        out.le16(0)?;
        out.le16(0)?;
        out.le32(0)?;
        out.le32(u32::try_from(record.at).unwrap_or(u32::MAX))?;
        out.raw(record.name.as_bytes())?;
    }
    // Both counts are read off the file as it stands, before the record that states them is
    // started: a size measured after the head has been written is twelve bytes of head too big,
    // and a reader walking the table then runs off the end of it into the record itself.
    let size = out.written - start;
    let count = u16::try_from(table.len()).unwrap_or(u16::MAX);
    out.le32(END)?;
    out.le16(0)?;
    out.le16(0)?;
    out.le16(count)?;
    out.le16(count)?;
    out.le32(u32::try_from(size).unwrap_or(u32::MAX))?;
    out.le32(u32::try_from(start).unwrap_or(u32::MAX))?;
    out.le16(0)?;
    Ok(table.len() as u32)
}

/// A member as the table at the end of the file describes it.
struct Record<'a> {
    /// Where the member's local header began, which is how a reader finds its data.
    at: u64,
    size: u32,
    crc: u32,
    name: &'a str,
}

fn name_len(name: &str) -> u16 {
    u16::try_from(name.len()).unwrap_or(u16::MAX)
}

/// A member's bytes, all of them, copied without holding them.
fn copy<W: Write>(w: &mut W, source: &mut dyn Read, mut left: u32) -> io::Result<()> {
    let mut buf = [0u8; 64 * 1024];
    while left > 0 {
        let want = (left as usize).min(buf.len());
        let got = match source.read(&mut buf[..want]) {
            Ok(got) => got,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if got == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("a member ended with {left} of its own bytes missing"),
            ));
        }
        w.write_all(&buf[..got])?;
        left -= got as u32;
    }
    Ok(())
}

/// A writer that knows how far it is, because both tables are built from offsets.
struct Counted<W> {
    w: W,
    written: u64,
}

impl<W: Write> Write for Counted<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let got = self.w.write(buf)?;
        self.written += got as u64;
        Ok(got)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

impl<W: Write> Counted<W> {
    fn raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.w.write_all(bytes)?;
        self.written += bytes.len() as u64;
        Ok(())
    }

    fn le32(&mut self, value: u32) -> io::Result<()> {
        self.raw(&value.to_le_bytes())
    }

    fn le16(&mut self, value: u16) -> io::Result<()> {
        self.raw(&value.to_le_bytes())
    }
}

/// Today and now, in the two packed fields every header carries. The format's clock starts at
/// 1980 and its year field runs out in 2107, so a box whose clock says otherwise gets a date at
/// the nearest end rather than one that wraps into 1981 — the pages were scanned now, and a
/// member stamped 1981 reads as an old file nobody put there.
///
/// The seconds are UTC, since that is what the box's clock is kept in and this crate has no
/// reason to go reading `/usr/share/zoneinfo`; a viewer shows the member's date a few hours from
/// when it was put on the glass, which is what a date inside an archive of scans is worth.
fn dos_now() -> (u16, u16) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    let (year, month, day) = crate::pdf::civil_from_days(days);
    let year = year.clamp(1980, 2107) as u16;
    (
        (u16::try_from(rest / 3600).unwrap_or(23) << 11)
            | (u16::try_from((rest % 3600) / 60).unwrap_or(59) << 5)
            | (u16::try_from((rest % 60) / 2).unwrap_or(29)),
        ((year - 1980) << 9) | (u16::try_from(month).unwrap_or(1) << 5)
            | u16::try_from(day).unwrap_or(1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The smallest thing a reader has to be: the headers, back out of the bytes.
    struct Peek<'a> {
        bytes: &'a [u8],
        at: usize,
    }

    impl<'a> Peek<'a> {
        fn le16(&mut self) -> u16 {
            let at = self.at;
            self.at += 2;
            u16::from_le_bytes(self.bytes[at..at + 2].try_into().unwrap())
        }

        fn le32(&mut self) -> u32 {
            let at = self.at;
            self.at += 4;
            u32::from_le_bytes(self.bytes[at..at + 4].try_into().unwrap())
        }

        fn text(&mut self, len: usize) -> &'a str {
            let at = self.at;
            self.at += len;
            std::str::from_utf8(&self.bytes[at..at + len]).unwrap()
        }
    }

    /// Walk a written archive the way a reader does: find the end record, read the table, and
    /// use each entry's offset to reach its member and take its bytes out of the file.
    fn entries(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        let end = bytes
            .windows(4)
            .rposition(|w| w == END.to_le_bytes())
            .expect("no end of central directory record");
        let mut at = Peek { bytes, at: end + 4 };
        at.le16();
        at.le16();
        let on_disk = at.le16();
        let total = at.le16();
        let size = at.le32();
        let start = at.le32();
        assert_eq!(on_disk, total, "one disk is all there is here");

        let mut at = Peek {
            bytes,
            at: start as usize,
        };
        let tail = (start + size) as usize;
        let mut out = Vec::new();
        while at.at < tail {
            assert_eq!(at.le32(), CENTRAL);
            at.le16();
            at.le16();
            at.le16();
            assert_eq!(at.le16(), 0, "members are stored, not deflated");
            at.le16();
            at.le16();
            let crc = at.le32();
            let packed = at.le32();
            let len = at.le32();
            assert_eq!(packed, len);
            let wide = at.le16() as usize;
            at.le16();
            at.le16();
            at.le16();
            at.le16();
            at.le32();
            let local = at.le32() as usize;
            // The table's entry is fixed-size up to its name, which comes last.
            let name = at.text(wide).to_string();

            let mut at = Peek { bytes, at: local };
            assert_eq!(at.le32(), LOCAL, "{name} is not where the table says");
            at.le16();
            at.le16();
            at.le16();
            at.le16();
            at.le16();
            assert_eq!(at.le32(), crc, "{name}'s two copies of the CRC agree");
            assert_eq!(at.le32(), len);
            assert_eq!(at.le32(), len);
            let wide = at.le16() as usize;
            at.le16();
            assert_eq!(at.text(wide), name);
            let body = bytes[at.at..at.at + len as usize].to_vec();
            assert_eq!(crc32(&body), crc, "{name}'s CRC is its bytes'");
            out.push((name, body));
        }
        assert_eq!(out.len(), total as usize);
        out
    }

    fn archive(pages: &[(&str, &[u8])]) -> Vec<u8> {
        let mut bodies: Vec<std::io::Cursor<&[u8]>> = pages
            .iter()
            .map(|(_, bytes)| std::io::Cursor::new(*bytes))
            .collect();
        let mut members = pages
            .iter()
            .zip(bodies.iter_mut())
            .map(|((name, bytes), body)| Member {
                name,
                len: bytes.len() as u64,
                crc: crc32(bytes),
                body,
            })
            .collect::<Vec<_>>();
        let mut out = Vec::new();
        assert_eq!(merge(&mut out, &mut members).unwrap(), pages.len() as u32);
        out
    }

    #[test]
    fn a_stored_member_is_its_own_bytes_and_its_own_crc() {
        let first = b"\xff\xd8\xff\xe0a jpeg of sorts".to_vec();
        let second = b"\x89PNG\x0d\x0aanother one".to_vec();
        let bytes = archive(&[("1.jpg", &first), ("2.png", &second)]);
        let back = entries(&bytes);
        assert_eq!(back.len(), 2, "both pages are in the archive");
        assert_eq!(back[0], ("1.jpg".into(), first.clone()));
        assert_eq!(back[1], ("2.png".into(), second.clone()), "in order");
        assert!(
            bytes.starts_with(&LOCAL.to_le_bytes()),
            "a file that starts with its first member"
        );
    }

    #[test]
    fn the_digest_and_the_inline_crc_are_the_same_count() {
        let page = vec![0x5Au8; 200_000];
        assert_eq!(
            digest(std::io::Cursor::new(&page)).unwrap(),
            crc32(&page),
            "walking a reader counts what a slice counts"
        );
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926, "the check value");
        assert_eq!(crc32(b""), 0, "and nothing is zero");
    }

    #[test]
    fn a_member_that_stops_short_of_its_own_length_is_an_error() {
        let mut body = std::io::Cursor::new(vec![0u8; 8]);
        let mut members = vec![Member {
            name: "1.jpg",
            len: 40,
            crc: crc32(&[0u8; 8]),
            body: &mut body,
        }];
        let mut out = Vec::new();
        let e = merge(&mut out, &mut members).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn an_archive_of_nothing_is_refused_before_a_byte_is_written() {
        let mut out: Vec<u8> = Vec::new();
        let none: &mut [Member<'_>] = &mut [];
        let e = merge(&mut out, none).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        assert!(out.is_empty());
    }

    #[test]
    fn the_stored_date_is_the_one_the_format_can_hold() {
        let (time, date) = dos_now();
        assert!(date >> 9 <= 127, "the year field does not wrap");
        assert!(date & 0x1F >= 1 && date & 0x1F <= 31, "day {}", date & 0x1F);
        assert!(((date >> 5) & 0xF) >= 1 && ((date >> 5) & 0xF) <= 12, "month");
        assert!(time >> 11 <= 23, "hour {}", time >> 11);
    }
}
