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
//!
//! A merge of several filed pages into one document does not go through samples at
//! all: [`merge`] reads the IFD of each page, moves the entries that only state a
//! number, copies the strip payloads as the bytes they already are, and rewrites the
//! two things a second page changes — the strip addresses and the previous page's
//! `NextIFD`.

use crate::raster::{no_data, Format, Geometry, Raster};
use std::collections::HashMap;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};

/// How much raw picture one strip holds: big enough that an A4 page needs a strip
/// table of a kilobyte rather than ten, small enough that a decoder can hand back one
/// strip without allocating the page.
const STRIP_BYTES: usize = 64 * 1024;

/// Where the first IFD lives, which is also the number the header states.
const IFD_AT: u64 = 8;

/// The tags this file writes, as the spec numbers them.
const T_NEW_SUBFILE_TYPE: u16 = 254;
const T_IMAGE_WIDTH: u16 = 256;
const T_IMAGE_LENGTH: u16 = 257;
const T_BITS_PER_SAMPLE: u16 = 258;
const T_COMPRESSION: u16 = 259;
const T_PHOTOMETRIC: u16 = 262;
const T_FILL_ORDER: u16 = 266;
const T_STRIP_OFFSETS: u16 = 273;
const T_SAMPLES_PER_PIXEL: u16 = 277;
const T_ROWS_PER_STRIP: u16 = 278;
const T_STRIP_BYTE_COUNTS: u16 = 279;
const T_X_RESOLUTION: u16 = 282;
const T_Y_RESOLUTION: u16 = 283;
const T_RESOLUTION_UNIT: u16 = 296;
const T_PREDICTOR: u16 = 317;
const T_BLACK_IS_WHITE: u16 = 318;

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
        // One page per file, ending its own chain. [`merge`] is what joins several.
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

/// Reading a file and moving about inside it, which a `dyn Read + Seek` cannot say: past
/// the first trait only auto traits are allowed. A merge needs both because an IFD points
/// all over the file it describes.
pub trait SeekRead: Read + Seek {}
impl<T: Read + Seek> SeekRead for T {}

/// One TIFF that is already written, as [`merge`] takes it.
pub struct Sheet<'a> {
    pub tiff: &'a mut dyn SeekRead,
}

/// How many pages a file holds, or the reason [`merge`] would refuse it. Cheap: an IFD
/// chain is a few hundred bytes and no pixel is read.
///
/// A caller about to stream an answer needs this before its status line goes out, because
/// a half-written document cannot be called back into a status code. The same walk happens
/// again inside [`merge`], which is the cheaper of two evils: an IFD is small, and carrying
/// parsed pages across an API boundary would mean making them public.
pub fn pages(sheet: &mut Sheet<'_>) -> io::Result<u32> {
    let mut carried = Vec::new();
    carry(&mut *sheet.tiff, 0, &mut carried)?;
    if carried.is_empty() {
        return Err(no_sheet("the file has a header and no page behind it"));
    }
    Ok(u32::try_from(carried.len()).unwrap_or(0))
}

/// Several one-page TIFFs as one file, which is what a batch of scans needs in order
/// to be one document.
///
/// A multi-page TIFF is a header and a chain of IFDs, and almost everything a page
/// states about itself is either a number or a run of bytes the merge has no reason to
/// understand: the compression, the photometric interpretation, the bits per sample,
/// the length of each strip. So the payloads go from one file into the next with
/// [`io::copy`] and nothing is decoded or squeezed a second time. Only two facts change
/// — where each strip now sits, and what the page before points at — and both are
/// arithmetic on sizes that are already in the IFDs, so the whole file is planned to the
/// byte and then written forwards once, the way [`Page::write`] needs its lengths before
/// it can write them.
///
/// Pages are taken in the order given. Returns the number of pages, which is the number
/// of IFDs in the chain.
pub fn merge<W: Write>(mut w: W, sheets: &mut [Sheet<'_>]) -> io::Result<u32> {
    if sheets.is_empty() {
        return Err(no_sheet("there is no page here to merge"));
    }
    let mut pages: Vec<Carried> = Vec::new();
    for (file, sheet) in sheets.iter_mut().enumerate() {
        carry(sheet.tiff, file, &mut pages)?;
    }
    if pages.is_empty() {
        return Err(no_sheet("none of these files has a page in it"));
    }

    // Where everything goes, before any byte is written. An IFD is two bytes of count,
    // twelve per entry, and the next pointer; then the values too big for an entry, each
    // on a boundary; then the strip payloads, back to back at the lengths the source
    // states — which is why those lengths are copied rather than counted out again.
    let past = "the merged file would pass 4 GB, which is past what a classic TIFF can point at";
    let mut at = 8u64;
    for page in &mut pages {
        page.ifd_at = u64::from(fits(at, past)?);
        at = align4(at + 2 + 12 * u64::try_from(page.entries.len()).unwrap_or(0) + 4);
        for held in &mut page.entries {
            if held.inline {
                continue;
            }
            held.at = u64::from(fits(at, past)?);
            at = align4(at + held.bytes.len() as u64);
        }
        let mut body = align4(at);
        for strip in &mut page.strips {
            strip.at = u64::from(fits(body, past)?);
            body += strip.len;
        }
        at = body;
    }
    // Now that the addresses exist they can go into the table that states them. The list
    // is one long per strip either way, so the entry keeps the room the layout gave it.
    for page in &mut pages {
        let Some(i) = page.offsets else { continue };
        let held = &mut page.entries[i];
        held.bytes = page
            .strips
            .iter()
            .flat_map(|strip| (strip.at as u32).to_le_bytes())
            .collect();
    }

    w.write_all(b"II")?;
    short(&mut w, 42)?;
    long(&mut w, pages[0].ifd_at as u32)?;
    let mut at = 8u64;
    for (n, page) in pages.iter().enumerate() {
        let source = &mut *sheets[page.file].tiff;
        fill(&mut w, &mut at, page.ifd_at)?;
        short(&mut w, page.entries.len() as u16)?;
        at += 2;
        for held in &page.entries {
            entry(&mut w, held.tag, held.kind, held.count, held.stated())?;
            at += 12;
        }
        // The chain is the only thing that says a TIFF has more than one page in it.
        long(
            &mut w,
            pages.get(n + 1).map_or(0, |next| next.ifd_at as u32),
        )?;
        at += 4;
        for held in &page.entries {
            if held.inline {
                continue;
            }
            fill(&mut w, &mut at, held.at)?;
            w.write_all(&held.bytes)?;
            at += held.bytes.len() as u64;
        }
        for strip in &page.strips {
            fill(&mut w, &mut at, strip.at)?;
            source.seek(SeekFrom::Start(strip.from))?;
            let mut rest = (&mut *source).take(strip.len);
            let copied = io::copy(&mut rest, &mut w)?;
            if copied != strip.len {
                return Err(no_sheet(format!(
                    "a strip ended with {} of its own bytes still missing",
                    strip.len - copied
                )));
            }
            at += strip.len;
        }
    }
    Ok(u32::try_from(pages.len()).unwrap_or(0))
}

/// One entry as the merge holds it: the tag and its shape, and the value already in
/// this file's element order.
struct Held {
    tag: u16,
    kind: u16,
    count: u32,
    /// The value's bytes, little-endian per element: the entry's own four when the value
    /// fits there, the whole list when it does not.
    bytes: Vec<u8>,
    inline: bool,
    /// Where [`merge`] put `bytes`, which is what a non-inline entry states instead of a
    /// value.
    at: u64,
}

impl Held {
    /// The four bytes an entry carries: the value itself, or the address of it.
    fn stated(&self) -> u32 {
        if self.inline {
            let mut field = [0u8; 4];
            field[..self.bytes.len().min(4)].copy_from_slice(&self.bytes[..self.bytes.len().min(4)]);
            u32::from_le_bytes(field)
        } else {
            self.at as u32
        }
    }
}

/// A strip, as the source says where it is and as the merge decides where it goes.
struct Strip {
    from: u64,
    len: u64,
    at: u64,
}

/// One page read out of a source file, with the entry to rewrite remembered.
struct Carried {
    file: usize,
    entries: Vec<Held>,
    strips: Vec<Strip>,
    /// Which entry is the strip table, and so which one `merge` fills with new addresses.
    offsets: Option<usize>,
    ifd_at: u64,
}

/// A file's whole IFD chain, appended to `into` in order.
fn carry(r: &mut dyn SeekRead, file: usize, into: &mut Vec<Carried>) -> io::Result<()> {
    let size = r.seek(SeekFrom::End(0))?;
    r.seek(SeekFrom::Start(0))?;
    let mut head = [0u8; 8];
    if r.read_exact(&mut head).is_err() {
        return Err(no_sheet("a file shorter than its own eight-byte header"));
    }
    // Only the byte order this writer produces: the entries are moved as numbers, and
    // turning a foreign file's around would need a decoder for the values as well.
    if &head[..2] != b"II" {
        return Err(no_sheet("only a little-endian TIFF is merged, which is what a scan here is written as"));
    }
    if word(&head[2..4], 2) != 42 {
        return Err(no_sheet(
            "not a classic TIFF: the magic is not 42, and a BigTIFF chain is laid out differently",
        ));
    }
    let mut at = word(&head[4..8], 4);
    let mut walked = 0;
    while at != 0 {
        walked += 1;
        if walked > 64 {
            return Err(no_sheet("more than 64 pages in one file, which is a loop rather than a document"));
        }
        if at + 2 > size {
            return Err(no_sheet("an IFD offset points past the end of the file"));
        }
        r.seek(SeekFrom::Start(at))?;
        let mut count = [0u8; 2];
        if r.read_exact(&mut count).is_err() {
            return Err(no_sheet("the file ends where an IFD's entry count should be"));
        }
        let entries = word(&count, 2) as u64;
        if at + 2 + 12 * entries + 4 > size {
            return Err(no_sheet("an IFD claims more entries than its own file holds"));
        }
        let mut page = Carried {
            file,
            entries: Vec::with_capacity(usize::try_from(entries).unwrap_or(0)),
            strips: Vec::new(),
            offsets: None,
            ifd_at: 0,
        };
        // Each entry is read by address rather than in sequence, because a value that
        // does not fit in an entry sends the reader elsewhere and leaves no position
        // worth coming back to.
        let mut here = at + 2;
        for _ in 0..entries {
            r.seek(SeekFrom::Start(here))?;
            here += 12;
            let mut raw = [0u8; 12];
            r.read_exact(&mut raw)?;
            let tag = word(&raw[..2], 2) as u16;
            let kind = word(&raw[2..4], 2) as u16;
            let count = word(&raw[4..8], 4) as u32;
            let Some(wide) = width_of(kind) else {
                return Err(no_sheet(format!(
                    "tag {tag} is type {kind}, which this merge cannot read"
                )));
            };
            if (322..=327).contains(&tag) {
                return Err(no_sheet(
                    "a tiled page is not built from strips, and a merge copies strips",
                ));
            }
            if !carried(tag) {
                return Err(no_sheet(format!(
                    "tag {tag} is not one a merge of scanned pages carries: it would be left behind"
                )));
            }
            if matches!(tag, T_STRIP_OFFSETS | T_STRIP_BYTE_COUNTS) && kind != TYPE_LONG {
                return Err(no_sheet("the strip tables are not lists of longs"));
            }
            let total = u64::from(wide) * u64::from(count);
            let (bytes, inline) = if total <= 4 {
                // The entry's own four bytes, padding and all: a reader looks at `count`
                // of them and nothing else, so moving them verbatim moves the value.
                (raw[8..12].to_vec(), true)
            } else {
                let len = usize::try_from(total).map_err(|_| {
                    no_sheet(format!("tag {tag} claims a value of {total} bytes"))
                })?;
                let from = word(&raw[8..12], 4);
                if from + len as u64 > size {
                    return Err(no_sheet(format!(
                        "tag {tag} points at byte {from} for {len} of them, past the end of the file"
                    )));
                }
                r.seek(SeekFrom::Start(from))?;
                let mut block = vec![0u8; len];
                r.read_exact(&mut block)?;
                (block, false)
            };
            page.entries.push(Held {
                tag,
                kind,
                count,
                bytes,
                inline,
                at: 0,
            });
        }
        let mut next = [0u8; 4];
        r.seek(SeekFrom::Start(here))?;
        if r.read_exact(&mut next).is_err() {
            return Err(no_sheet("the file ends where an IFD's next pointer should be"));
        }
        at = word(&next, 4);

        // 254 says which page of a document a page is. Every page of a merge is a whole
        // image of its own, so the claim is rewritten rather than carried over.
        if let Some(held) = page
            .entries
            .iter_mut()
            .find(|held| held.tag == T_NEW_SUBFILE_TYPE)
        {
            held.bytes = vec![0; 4];
            held.inline = true;
        }
        strips(page, size, into)?;
    }
    Ok(())
}

/// The strips of one page, as source addresses, and the page pushed when they are there.
fn strips(mut page: Carried, size: u64, into: &mut Vec<Carried>) -> io::Result<()> {
    let mut where_at = None;
    let mut how_long = None;
    for (i, held) in page.entries.iter().enumerate() {
        match held.tag {
            T_STRIP_OFFSETS => where_at = Some(i),
            T_STRIP_BYTE_COUNTS => how_long = Some(i),
            _ => {}
        }
    }
    let (Some(i), Some(j)) = (where_at, how_long) else {
        return Err(no_sheet("a page that states no strip table has nothing to copy"));
    };
    let from = values(&page.entries[i]);
    let len = values(&page.entries[j]);
    if from.len() != len.len() {
        return Err(no_sheet(format!(
            "a page states {} strip offsets and {} strip lengths",
            from.len(),
            len.len()
        )));
    }
    page.offsets = Some(i);
    for (from, len) in from.into_iter().zip(len) {
        if u64::from(from) + u64::from(len) > size {
            return Err(no_sheet(format!(
                "the strip at byte {from} of {len} of them runs past the end of the file"
            )));
        }
        page.strips.push(Strip {
            from: u64::from(from),
            len: u64::from(len),
            at: 0,
        });
    }
    into.push(page);
    Ok(())
}

/// The values of an entry, in the order the file states them.
fn values(held: &Held) -> Vec<u32> {
    let wide = width_of(held.kind).unwrap_or(4) as usize;
    held.bytes
        .chunks(wide)
        // An inline value is the entry's whole four bytes, which may be more than the
        // `count` values it actually holds.
        .take(usize::try_from(held.count).unwrap_or(0))
        .map(|chunk| {
            let mut field = [0u8; 4];
            field[..chunk.len()].copy_from_slice(chunk);
            u32::from_le_bytes(field)
        })
        .collect()
}

/// How many bytes one value of this type is, or `None` for a type the merge would have to
/// interpret rather than move.
fn width_of(kind: u16) -> Option<u32> {
    match kind {
        1 | 2 | 6 | 7 => Some(1),
        3 => Some(2),
        4 => Some(4),
        // A rational is two longs, and each of them is its own number.
        5 => Some(8),
        _ => None,
    }
}

/// Every tag a merge is willing to move, which is the set [`Page::write`] emits plus the
/// neighbours that only state a number a decoder needs in order to read the strips.
/// Anything else is refused by number rather than passed through: an entry this writer
/// does not understand may point at bytes a merge has no reason to copy, and a file that
/// dangles an offset is a worse answer than one that says no.
fn carried(tag: u16) -> bool {
    matches!(
        tag,
        T_NEW_SUBFILE_TYPE
            | T_IMAGE_WIDTH
            | T_IMAGE_LENGTH
            | T_BITS_PER_SAMPLE
            | T_COMPRESSION
            | T_PHOTOMETRIC
            | T_FILL_ORDER
            | T_STRIP_OFFSETS
            | T_SAMPLES_PER_PIXEL
            | T_ROWS_PER_STRIP
            | T_STRIP_BYTE_COUNTS
            | T_X_RESOLUTION
            | T_Y_RESOLUTION
            | T_RESOLUTION_UNIT
            | T_PREDICTOR
            | T_BLACK_IS_WHITE
    )
}

/// The number an entry's bytes state, in the only order a merge reads.
fn word(bytes: &[u8], wide: usize) -> u64 {
    let mut raw = [0u8; 8];
    raw[..wide].copy_from_slice(&bytes[..wide]);
    u64::from_le_bytes(raw)
}

/// An offset a classic TIFF can still state in its four-byte entry.
fn fits(at: u64, why: &str) -> io::Result<u32> {
    u32::try_from(at).map_err(|_| no_sheet(why))
}

fn no_sheet(reason: impl Into<String>) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("cannot be merged into a TIFF: {}", reason.into()),
    )
}

#[cfg(test)]
mod tests;