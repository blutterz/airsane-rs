//! TIFF encoding of one scanned page.
//!
//! TIFF is the format a person asks for when they want the scan without a lossy pass
//! over it, and it is the only one here whose header is a promise about the *whole*
//! file: the IFD states where every strip sits and how long it is, and the standard
//! puts that IFD behind an offset written into the first eight bytes. A socket cannot
//! be written back into, so the paths differ by what is knowable when the first byte
//! leaves. An uncompressed page is arithmetic — every strip is the same length — so
//! its table is written up front and the rows follow as the scanner sends them. A
//! compressed one is not, so its strips are squeezed into memory before the header
//! goes out: the cost is the size of the file, never the size of the page.
//!
//! What happens to the samples before they get here — gamma, brightness, the bit
//! order of a lineart frame — is the caller's business, as in [`crate::png`].

use crate::raster::{no_data, Format, Geometry, Raster};
use std::collections::HashMap;
use std::io::{self, Cursor, Read, Write};

/// How much raw picture one strip holds: big enough that an A4 page needs a strip
/// table of a kilobyte rather than ten, small enough that a decoder can hand back one
/// strip without allocating the page.
const STRIP_BYTES: usize = 64 * 1024;

/// Where the first IFD lives, which is also the number the header states.
const IFD_AT: u64 = 8;

/// The tags this file writes, as the spec numbers them.
const T_IMAGE_WIDTH: u16 = 256;
const T_IMAGE_LENGTH: u16 = 257;
const T_BITS_PER_SAMPLE: u16 = 258;
const T_COMPRESSION: u16 = 259;
const T_PHOTOMETRIC: u16 = 262;
const T_STRIP_OFFSETS: u16 = 273;
const T_SAMPLES_PER_PIXEL: u16 = 277;
const T_ROWS_PER_STRIP: u16 = 278;
const T_STRIP_BYTE_COUNTS: u16 = 279;
const T_X_RESOLUTION: u16 = 282;
const T_Y_RESOLUTION: u16 = 283;
const T_RESOLUTION_UNIT: u16 = 296;

const TYPE_SHORT: u16 = 3;
const TYPE_LONG: u16 = 4;
const TYPE_RATIONAL: u16 = 5;

/// The LZW codes the format reserves.
const CLEAR: u32 = 256;
const END_OF_INFO: u32 = 257;
const FIRST_FREE: u32 = 258;
/// A 12-bit code is the widest the format has, so the table is rebuilt instead of
/// growing past it.
const WIDEST: u32 = 12;

/// How the strip samples are packed. The file carries the number, so a client never
/// has to guess, and all three are lossless — which is the reason anybody asks for
/// this format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    /// Code 1: the samples exactly as the scanner sent them.
    None,
    /// Code 5: TIFF's LZW, what `TIF | @:pipeline.lzw-compressed` names.
    Lzw,
    /// Code 32773: PackBits, a run-length coder that needs neither a dictionary nor
    /// much CPU. Cheap on a paper-heavy page, useless on a photograph.
    PackBits,
}

impl Compression {
    /// The number the file says.
    fn code(self) -> u16 {
        match self {
            Compression::None => 1,
            Compression::Lzw => 5,
            Compression::PackBits => 32773,
        }
    }
}

/// One page as the file has to describe it. The height is always known by the time a
/// `Page` exists: an unsaid one is counted first, which is [`encode`]'s business.
struct Page {
    width: u32,
    height: u32,
    format: Format,
    compression: Compression,
    dpi: u16,
    rows_per_strip: u32,
    /// `StripByteCounts`. Arithmetic for an uncompressed page, measured for the two
    /// that squeeze, which is why [`encode`] writes the header only once they are known.
    counts: Vec<u32>,
}

impl Page {
    fn new(geom: Geometry, compression: Compression, dpi: u16) -> Page {
        let height = geom.height.unwrap_or(0);
        let row = geom.row_bytes().max(1);
        let rows_per_strip = u32::try_from(STRIP_BYTES / row).unwrap_or(1).max(1);
        let counts = match compression {
            Compression::None => (0..Page::strips_of(height, rows_per_strip))
                .map(|at| {
                    let rows = rows_per_strip.min(height - at * rows_per_strip);
                    u32::try_from(usize::try_from(rows).unwrap_or(usize::MAX) * row)
                        .unwrap_or(u32::MAX)
                })
                .collect(),
            _ => Vec::new(),
        };
        Page {
            width: geom.width,
            height,
            format: geom.format,
            compression,
            dpi,
            rows_per_strip,
            counts,
        }
    }

    fn strips(&self) -> u32 {
        Page::strips_of(self.height, self.rows_per_strip)
    }

    fn strips_of(height: u32, rows_per_strip: u32) -> u32 {
        height.div_ceil(rows_per_strip.max(1)).max(1)
    }

    fn channels(&self) -> u32 {
        self.format.channels() as u32
    }

    /// Entries, and therefore the size of the IFD. The three resolution tags are one
    /// decision: a page that does not know its dpi does not claim one.
    fn tags(&self) -> u32 {
        if self.dpi > 0 {
            12
        } else {
            9
        }
    }

    /// Where the out-of-line values go, each on a four-byte boundary, and where the
    /// pixels therefore start.
    fn layout(&self) -> Layout {
        let mut at = align4(IFD_AT + 2 + 12 * u64::from(self.tags()) + 4);
        let mut place = |len: u64| {
            let here = at;
            at = align4(here + len);
            here
        };
        let bits = if self.channels() > 2 {
            place(u64::from(self.channels()) * 2)
        } else {
            0
        };
        // A single strip is one four-byte value, and one four-byte value is the whole
        // entry: a table for it would be a promise the entry cannot make.
        let strips = self.strips();
        let (offsets, counts) = if strips > 1 {
            (place(u64::from(strips) * 4), place(u64::from(strips) * 4))
        } else {
            (0, 0)
        };
        let resolutions = if self.dpi > 0 { place(16) } else { 0 };
        Layout {
            bits,
            offsets,
            counts,
            resolutions,
            body: at,
        }
    }

    /// Header, IFD, and the values too big to live inside an entry. The caller writes
    /// from [`Layout::body`] onwards.
    fn write<W: Write>(&self, w: &mut W, l: &Layout) -> io::Result<()> {
        // A set bit is ink, which is the convention `jpeg::samples` and the thumbnail
        // tee already use; WhiteIsZero (0) is that claim in TIFF's words. For the
        // greys, 0 is black and full scale is paper, which is BlackIsZero (1).
        let photometric: u32 = match self.format {
            Format::Mono1 => 0,
            Format::Gray8 | Format::Gray16 => 1,
            Format::Rgb8 | Format::Rgb16 => 2,
        };
        let bits = u32::from(self.format.bits_per_sample());
        let channels = self.channels();
        let strips = self.strips();
        let first = self.counts.first().copied().unwrap_or(0);

        w.write_all(b"II")?;
        short(w, 42)?;
        long(w, IFD_AT as u32)?;
        short(w, self.tags() as u16)?;
        entry(w, T_IMAGE_WIDTH, TYPE_LONG, 1, self.width)?;
        entry(w, T_IMAGE_LENGTH, TYPE_LONG, 1, self.height)?;
        // Three samples do not fit in an entry's four bytes, so colour points at a
        // list while grey states the number inline.
        entry(
            w,
            T_BITS_PER_SAMPLE,
            TYPE_SHORT,
            channels,
            if channels > 2 { l.bits as u32 } else { bits },
        )?;
        entry(w, T_COMPRESSION, TYPE_SHORT, 1, u32::from(self.compression.code()))?;
        entry(w, T_PHOTOMETRIC, TYPE_SHORT, 1, photometric)?;
        entry(
            w,
            T_STRIP_OFFSETS,
            TYPE_LONG,
            strips,
            if strips > 1 { l.offsets as u32 } else { l.body as u32 },
        )?;
        entry(w, T_SAMPLES_PER_PIXEL, TYPE_SHORT, 1, channels)?;
        entry(w, T_ROWS_PER_STRIP, TYPE_LONG, 1, self.rows_per_strip)?;
        entry(
            w,
            T_STRIP_BYTE_COUNTS,
            TYPE_LONG,
            strips,
            if strips > 1 { l.counts as u32 } else { first },
        )?;
        if self.dpi > 0 {
            entry(w, T_X_RESOLUTION, TYPE_RATIONAL, 1, l.resolutions as u32)?;
            entry(w, T_Y_RESOLUTION, TYPE_RATIONAL, 1, (l.resolutions + 8) as u32)?;
            // 2 = inches, which is what a dpi number means.
            entry(w, T_RESOLUTION_UNIT, TYPE_SHORT, 1, 2)?;
        }
        // One page per file. A multi-page TIFF is a chain of these, which is #57.
        long(w, 0)?;

        let mut at = IFD_AT + 2 + 12 * u64::from(self.tags()) + 4;
        // Every out-of-line value starts on a boundary, and the boundary is what the pixels
        // are measured from — so it is padded to even when a one-strip file writes no table.
        let pad = align4(at);
        fill(w, &mut at, pad)?;
        if channels > 2 {
            fill(w, &mut at, l.bits)?;
            for _ in 0..channels {
                short(w, bits as u16)?;
            }
            at += u64::from(channels) * 2;
        }
        if strips > 1 {
            fill(w, &mut at, l.offsets)?;
            let mut offset = l.body;
            for count in &self.counts {
                long(w, offset as u32)?;
                offset += u64::from(*count);
                at += 4;
            }
            fill(w, &mut at, l.counts)?;
            for count in &self.counts {
                long(w, *count)?;
                at += 4;
            }
        }
        if self.dpi > 0 {
            fill(w, &mut at, l.resolutions)?;
            // RATIONAL is a numerator and a denominator: whole dots per inch.
            for _ in 0..2 {
                long(w, u32::from(self.dpi))?;
                long(w, 1)?;
            }
            at += 16;
        }
        // Whatever is left between the last value and the pixels is padding the layout
        // counted and this writer has not yet emitted.
        fill(w, &mut at, l.body)?;
        debug_assert_eq!(at, l.body, "the layout and the writer disagree");
        Ok(())
    }
}

/// The out-of-line addresses, as the IFD states them.
struct Layout {
    bits: u64,
    offsets: u64,
    counts: u64,
    resolutions: u64,
    body: u64,
}

/// A page as TIFF, written as it is read. Returns the number of rows that went in.
pub fn encode<W: Write, R: Read>(
    w: W,
    raster: &mut Raster<R>,
    dpi: u16,
    compression: Compression,
) -> io::Result<u32> {
    let geom = raster.geometry();
    let Some(height) = geom.height else {
        return buffered(w, raster, dpi, compression);
    };
    if height == 0 || geom.width == 0 {
        return Err(no_data());
    }
    let page = Page::new(geom, compression, dpi);
    match compression {
        Compression::None => plain(w, raster, &page),
        _ => squeezed(w, raster, &page),
    }
}

/// The unsaid-height case: the file states `ImageLength` before any sample exists, so
/// the page is counted first — the same trade [`crate::png`] makes.
fn buffered<W: Write, R: Read>(
    w: W,
    raster: &mut Raster<R>,
    dpi: u16,
    compression: Compression,
) -> io::Result<u32> {
    let geom = raster.geometry();
    let (page, height) = raster.read_page()?;
    if height == 0 {
        return Err(no_data());
    }
    let counted = Geometry {
        height: Some(height),
        ..geom
    };
    encode(
        w,
        &mut Raster::new(Cursor::new(page), counted),
        dpi,
        compression,
    )
}

/// Uncompressed: the strip table is arithmetic, so the header goes out first and the
/// rows follow one at a time.
fn plain<W: Write, R: Read>(
    mut w: W,
    raster: &mut Raster<R>,
    page: &Page,
) -> io::Result<u32> {
    let layout = page.layout();
    page.write(&mut w, &layout)?;
    let mut row = Vec::new();
    let mut rows = 0u32;
    while rows < page.height {
        if !raster.next_row(&mut row)? {
            break;
        }
        w.write_all(&row)?;
        rows += 1;
    }
    if rows != page.height {
        return Err(cut_short(rows, page.height));
    }
    Ok(rows)
}

/// Compressed: nothing can be promised until every strip has been squeezed, so the
/// strips are held — the size of the finished file, which for a page of paper is a
/// fraction of the page and is the whole reason the format is asked for.
fn squeezed<W: Write, R: Read>(
    mut w: W,
    raster: &mut Raster<R>,
    page: &Page,
) -> io::Result<u32> {
    let row_bytes = page.format.row_bytes(page.width).max(1);
    let mut body: Vec<u8> = Vec::new();
    let mut counts = Vec::with_capacity(page.strips() as usize);
    let mut raw: Vec<u8> = Vec::with_capacity(usize::try_from(page.rows_per_strip).unwrap_or(0) * row_bytes);
    let mut row = Vec::new();
    let mut rows = 0u32;
    while rows < page.height {
        raw.clear();
        let want = page.rows_per_strip.min(page.height - rows);
        let mut got = 0u32;
        while got < want {
            if !raster.next_row(&mut row)? {
                break;
            }
            raw.extend_from_slice(&row);
            got += 1;
        }
        if got == 0 {
            break;
        }
        rows += got;
        let from = body.len();
        match page.compression {
            Compression::Lzw => lzw(&raw, &mut body),
            // libtiff decodes PackBits a row at a time and discards what runs past the
            // row end, so no block may cross one — the same limit its own writer obeys.
            Compression::PackBits => {
                for row in raw.chunks(row_bytes) {
                    packbits(row, &mut body);
                }
            }
            Compression::None => body.extend_from_slice(&raw),
        }
        counts.push(u32::try_from(body.len() - from).unwrap_or(u32::MAX));
        if got < want {
            break;
        }
    }
    if rows != page.height {
        return Err(cut_short(rows, page.height));
    }
    let filled = Page { counts, ..*page };
    let layout = filled.layout();
    filled.write(&mut w, &layout)?;
    w.write_all(&body)?;
    Ok(rows)
}

fn cut_short(got: u32, promised: u32) -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        format!("the scan gave {got} rows of the {promised} it promised"),
    )
}

fn align4(at: u64) -> u64 {
    at.div_ceil(4) * 4
}

/// The padding between blocks, written rather than seeked over: this stream only goes
/// forwards.
fn fill<W: Write>(w: &mut W, at: &mut u64, to: u64) -> io::Result<()> {
    while *at < to {
        w.write_all(&[0])?;
        *at += 1;
    }
    Ok(())
}

fn short<W: Write>(w: &mut W, v: u16) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

fn long<W: Write>(w: &mut W, v: u32) -> io::Result<()> {
    w.write_all(&v.to_le_bytes())
}

/// One IFD entry. `value` is the value itself when it fits in four bytes and the
/// offset of it when it does not, which is the whole of TIFF's indirection.
fn entry<W: Write>(w: &mut W, tag: u16, kind: u16, count: u32, value: u32) -> io::Result<()> {
    short(w, tag)?;
    short(w, kind)?;
    long(w, count)?;
    long(w, value)
}

/// TIFF's LZW: codes start nine bits wide and grow to twelve, 256 clears the
/// dictionary and 257 ends the strip, and codes are packed from the most significant
/// bit of the first byte. Each strip is its own stream, so a decoder can start
/// anywhere the strip table points.
fn lzw(input: &[u8], out: &mut Vec<u8>) {
    let mut bits = Packer {
        out,
        held: 0,
        waiting: 0,
        width: 9,
    };
    // A dictionary of `(prefix code, next byte)` — the pair a decoder can only have
    // learned by seeing it emitted.
    let mut table: HashMap<u32, u32> = HashMap::with_capacity(4096);
    let mut next = FIRST_FREE;
    bits.put(CLEAR);
    let mut prefix = match input.first() {
        Some(&first) => u32::from(first),
        None => {
            bits.put(END_OF_INFO);
            bits.flush();
            return;
        }
    };
    for &byte in &input[1..] {
        let pair = (prefix << 8) | u32::from(byte);
        if let Some(&code) = table.get(&pair) {
            prefix = code;
            continue;
        }
        bits.put(prefix);
        if next < (1 << WIDEST) {
            table.insert(pair, next);
            next += 1;
        }
        // The decoder only learns an entry one code after the writer assigns it, so the
        // writer has to raise the width one code earlier in its own count: it widens as
        // its table reaches 2**w, which is where a decoder reaches 2**w - 1. Get this
        // off by one and every code past the boundary is read one bit short.
        if next == (1 << bits.width) {
            if bits.width == WIDEST {
                // No room left for a code: say so and start the table again, which
                // is what the format does instead of widening past twelve bits.
                bits.put(CLEAR);
                table.clear();
                next = FIRST_FREE;
                bits.width = 9;
            } else {
                bits.width += 1;
            }
        }
        prefix = u32::from(byte);
    }
    bits.put(prefix);
    bits.put(END_OF_INFO);
    bits.flush();
}

/// Codes pushed into the stream MSB-first, a byte at a time as they fill up.
struct Packer<'a> {
    out: &'a mut Vec<u8>,
    held: u64,
    waiting: u32,
    width: u32,
}

impl Packer<'_> {
    fn put(&mut self, code: u32) {
        self.held = (self.held << self.width) | u64::from(code);
        self.waiting += self.width;
        while self.waiting >= 8 {
            self.waiting -= 8;
            self.out.push((self.held >> self.waiting) as u8);
        }
        self.held &= (1u64 << self.waiting) - 1;
    }

    /// The last partial byte, zero-filled on the right, as the format wants it.
    fn flush(&mut self) {
        if self.waiting > 0 {
            self.out
                .push(((self.held << (8 - self.waiting)) & 0xff) as u8);
            self.held = 0;
            self.waiting = 0;
        }
    }
}

/// PackBits: a run of three or more identical bytes costs two bytes, anything else is
/// copied in blocks of up to 128. Header 0..=127 means "copy the next n+1", 129..=255
/// means "repeat the next byte 258-n times", and 128 is a no-op nobody writes.
fn packbits(input: &[u8], out: &mut Vec<u8>) {
    let mut at = 0;
    let mut literal = 0;
    while at < input.len() {
        let mut run = 1;
        while run < 128 && at + run < input.len() && input[at + run] == input[at] {
            run += 1;
        }
        if run < 3 {
            at += 1;
            continue;
        }
        copy(out, input, literal, at);
        // 257 minus the run: three repeats are headed 254, a hundred and twenty-eight
        // are headed 129, and 128 in between is reserved to mean nothing.
        out.push((257 - u16::try_from(run).unwrap_or(0)) as u8);
        out.push(input[at]);
        at += run;
        literal = at;
    }
    copy(out, input, literal, input.len());
}

/// Flush the literal run that ends before `to`, in the blocks of 128 the format caps
/// them at.
fn copy(out: &mut Vec<u8>, input: &[u8], from: usize, to: usize) {
    let mut at = from;
    while to - at > 128 {
        out.push(127);
        out.extend_from_slice(&input[at..at + 128]);
        at += 128;
    }
    if to > at {
        out.push((to - at - 1) as u8);
        out.extend_from_slice(&input[at..to]);
    }
}

#[cfg(test)]
mod tests;
