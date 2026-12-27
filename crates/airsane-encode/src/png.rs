//! PNG encoding of one scanned page.
//!
//! PNG is the lossless answer a client asks for with `image/png`, and it is the
//! easy one to stream: the row length is fixed by the header, the IDAT chunks
//! append for as long as the page lasts, and 16-bit samples are native — so a
//! backend that hands over 16 bits needs no downsample on this path, unlike JPEG.
//!
//! What happens to the samples before they get here — gamma, the bit order of a
//! lineart frame — is the caller's business. This only writes what it is handed.

use crate::raster::{no_data, Format, Geometry, Raster};
use png::{
    AdaptiveFilterType, BitDepth, ColorType, Compression, EncodingError, Encoder, FilterType,
    PixelDimensions, Unit,
};
use std::borrow::Cow;
use std::io::{self, Read, Seek, SeekFrom, Write};

/// The eight bytes every PNG starts with, and the only honest answer to "is this a PNG".
const SIGNATURE: [u8; 8] = [137, b'P', b'N', b'G', 13, 10, 26, 10];

/// A page as PNG, written as it is read. Returns the number of rows that went in.
///
/// `dpi` lands in the `pHYs` chunk, which is how a viewer knows that a
/// 2480-pixel-wide page is 210 mm of paper rather than 2480 inches.
pub fn encode<W: Write, R: Read>(w: W, raster: &mut Raster<R>, dpi: u16) -> io::Result<u32> {
    let geom = raster.geometry();
    let Some(height) = geom.height else {
        return buffered(w, raster, dpi);
    };
    let mut writer = header(w, geom.width, height, geom.format, dpi)?;
    let mut row = Vec::new();
    let mut rows = 0u32;
    {
        // The stream writer is what keeps this a stream: it filters and deflates
        // one scanline at a time into an IDAT chunk instead of asking for the
        // whole page up front, which `write_image_data` does.
        let mut stream = writer
            .stream_writer()
            .map_err(|e| refused(e, geom))?;
        while raster.next_row(&mut row)? {
            stream.write_all(&row)?;
            rows += 1;
        }
        // A page that stopped early has already been promised to the header, so
        // the only honest answer left is that the scan was cut short.
        stream.finish().map_err(|e| {
            if rows < height {
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("the scan gave {rows} rows of the {height} it promised"),
                )
            } else {
                refused(e, geom)
            }
        })?;
    }
    writer.finish().map_err(|e| refused(e, geom))?;
    Ok(rows)
}

/// The unsaid-height case: count the rows first, which means holding the page.
///
/// An `epsonscan2` flatbed does say its height, so this is the rare path — but a
/// network backend that reports `-1` is not a broken daemon and the alternative is
/// refusing the scan. On a 1 GB box a buffered A4 at 300 dpi colour is 26 MB,
/// which is why the path above is the one worth having.
fn buffered<W: Write, R: Read>(w: W, raster: &mut Raster<R>, dpi: u16) -> io::Result<u32> {
    let geom = raster.geometry();
    let (page, height) = raster.read_page()?;
    if height == 0 {
        return Err(no_data());
    }
    let counted = Geometry {
        height: Some(height),
        ..geom
    };
    encode(w, &mut Raster::new(io::Cursor::new(page), counted), dpi)
}

fn header<W: Write>(
    w: W,
    width: u32,
    height: u32,
    format: Format,
    dpi: u16,
) -> io::Result<png::Writer<W>> {
    let (color, depth) = pixel_format(format);
    let mut enc = Encoder::new(w, width, height);
    enc.set_color(color);
    enc.set_depth(depth);
    // Picking per row between sub/up/average/paeth is what makes a lossless scan
    // small enough to be worth sending: a scanned line is mostly neighbours that
    // agree, and `Up` across a blank stretch of paper costs a row of zero bytes.
    enc.set_filter(FilterType::Paeth);
    enc.set_adaptive_filter(AdaptiveFilterType::Adaptive);
    // `Fast` rather than `Best`: the page is leaving over the network while it is
    // still being scanned, and a client that times out has no use for a file
    // several percent smaller.
    enc.set_compression(Compression::Fast);
    if dpi > 0 {
        // Pixels per metre, which is the only unit `pHYs` speaks: 300 dpi is
        // 11811 px/m, and a viewer that reads it shows the page at its size.
        let ppm = (f64::from(dpi) * 39.3701).round() as u32;
        enc.set_pixel_dims(Some(PixelDimensions {
            xppu: ppm,
            yppu: ppm,
            unit: Unit::Meter,
        }));
    }
    enc.write_header().map_err(|e| refused(e, geometry(width, height, format)))
}

/// The geometry as the raster would report it, for the errors raised before one
/// exists.
fn geometry(width: u32, height: u32, format: Format) -> Geometry {
    Geometry {
        width,
        height: Some(height),
        format,
        stride: format.row_bytes(width),
    }
}

fn pixel_format(format: Format) -> (ColorType, BitDepth) {
    match format {
        Format::Mono1 => (ColorType::Grayscale, BitDepth::One),
        Format::Gray8 => (ColorType::Grayscale, BitDepth::Eight),
        Format::Gray16 => (ColorType::Grayscale, BitDepth::Sixteen),
        Format::Rgb8 => (ColorType::Rgb, BitDepth::Eight),
        Format::Rgb16 => (ColorType::Rgb, BitDepth::Sixteen),
    }
}

/// What a PNG made here holds, without unpacking any of it.
///
/// The `IDAT` payloads in order are one zlib stream of filtered rows, which is exactly what a
/// PDF's `/FlateDecode` image with `/Predictor 15` asks for — so a lossless PDF page is this
/// stream plus the row geometry, and not a second encode of the picture.
///
/// `None` says the file is not one this module wrote: the geometry and the filter have to be
/// known rather than assumed, so an interlaced page, an alpha-carrying one, or a file whose
/// chunks do not add up is refused instead of described.
pub fn samples(png: &[u8]) -> Option<Samples<'_>> {
    let mut at = SIGNATURE.len();
    let mut head = None;
    let mut parts: Vec<&[u8]> = Vec::new();
    while png.len() >= at + 8 {
        let len = u32::from_be_bytes(png[at..at + 4].try_into().ok()?) as usize;
        let kind = &png[at + 4..at + 8];
        let body = png.get(at + 8..at + 8 + len)?;
        match kind {
            b"IHDR" => {
                let i = |n: usize| body.get(n).copied();
                head = Some((
                    u32::from_be_bytes(body.get(..4)?.try_into().ok()?),
                    u32::from_be_bytes(body.get(4..8)?.try_into().ok()?),
                    i(8)?,
                    i(9)?,
                    i(12)?,
                ));
            }
            b"IDAT" => parts.push(body),
            b"IEND" => break,
            _ => {}
        }
        // Four of length, four of type, the body, and the checksum that closes a chunk.
        at += 12 + len;
    }
    let (width, height, bit_depth, color, interlace) = head?;
    let colors = match color {
        0 => 1,
        2 => 3,
        _ => return None,
    };
    if interlace != 0 || parts.is_empty() {
        return None;
    }
    Some(Samples {
        width,
        height,
        colors,
        bit_depth,
        data: if parts.len() == 1 {
            Cow::Borrowed(parts[0])
        } else {
            Cow::Owned(parts.concat())
        },
    })
}

/// The parts of a PNG this daemon wrote that a PDF needs around them.
pub struct Samples<'a> {
    pub width: u32,
    pub height: u32,
    /// Samples per pixel: 1 for a grey or lineart page, 3 for colour.
    pub colors: u8,
    pub bit_depth: u8,
    /// The `IDAT` payloads, in the order they appeared. Joined when the encoder wrote more
    /// than one chunk, which is the price of describing a stream that cannot be seeked: the
    /// page is held twice for as long as the document around it is being written.
    pub data: Cow<'a, [u8]>,
}

/// A PNG page's rows, read out of the file instead of held.
///
/// [`samples`] needs the whole page in memory, which is nothing for the one page a scan arrives
/// as and ten pages of RAM for the batch it can become. This walks the chunk table once to
/// learn the geometry and the total, sits on the first `IDAT` payload, and then hands out the
/// same zlib stream a PDF's `/FlateDecode` page with `/Predictor 15` is made of — so a document
/// of lossless pages costs one buffer at a time, and nothing is decoded or squeezed again.
///
/// `Read` yields the payloads and nothing else: the framing, the checksums and the chunks that
/// are not rows stay inside, which is what lets [`crate::pdf`] copy a page it has never opened.
pub struct Idat<R> {
    r: R,
    /// Page size and coding, out of `IHDR`.
    pub width: u32,
    pub height: u32,
    /// Samples per pixel: 1 for a grey page, 3 for a colour one.
    pub colors: u8,
    pub bit_depth: u8,
    /// What the page was scanned at, out of `pHYs`, or 0 when the file says nothing about size.
    pub dpi: u16,
    /// Bytes of `IDAT` payload in the whole page, which is the `/Length` a PDF has to state
    /// before it copies a single one.
    pub len: u64,
    /// Payload left to hand out, and the part of it that is in the chunk being read.
    left: u64,
    chunk: u64,
}

impl<R: Read + Seek> Idat<R> {
    /// Measure a page by its chunks, then sit on the first row of its stream.
    ///
    /// A file this module did not write is refused rather than described, as in [`samples`]:
    /// interlacing, alpha and a palette each need a PDF colourspace or a row geometry that
    /// cannot be stated, and a page copied in anyway is a document that opens as noise.
    pub fn open(mut r: R) -> io::Result<Idat<R>> {
        let mut sign = [0u8; 8];
        let not_png = || {
            io::Error::new(io::ErrorKind::InvalidInput, "not a PNG this daemon wrote")
        };
        if r.read_exact(&mut sign).is_err() || sign != SIGNATURE {
            return Err(not_png());
        }
        let mut head = None;
        let mut dpi = 0u16;
        let mut first: Option<(u64, u64)> = None;
        let mut total = 0u64;
        loop {
            let mut chunk = [0u8; 8];
            if r.read_exact(&mut chunk).is_err() {
                // No `IEND` in sight, which is a file that stopped being written.
                return Err(not_png());
            }
            let len = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as u64;
            let body = r.stream_position()?;
            match &chunk[4..8] {
                b"IHDR" if len >= 13 => {
                    let mut i = [0u8; 13];
                    r.read_exact(&mut i)?;
                    head = Some((
                        u32::from_be_bytes(i[..4].try_into().unwrap()),
                        u32::from_be_bytes(i[4..8].try_into().unwrap()),
                        i[8],
                        i[9],
                        i[12],
                    ));
                }
                // Pixels per metre, which is the only unit `pHYs` speaks; a file with no unit
                // set says nothing, and the document's own dpi then sizes the page.
                b"pHYs" if len == 9 => {
                    let mut p = [0u8; 9];
                    r.read_exact(&mut p)?;
                    let xppu = u32::from_be_bytes(p[..4].try_into().unwrap());
                    if p[8] == 1 && xppu > 0 {
                        dpi = (f64::from(xppu) / 39.3701).round() as u16;
                    }
                }
                b"IDAT" => {
                    // A zero-length chunk is legal and says nothing, and sitting on one would
                    // make the reader below mistake the checksum for the next header.
                    if first.is_none() && len > 0 {
                        first = Some((body, len));
                    }
                    total += len;
                }
                b"IEND" => break,
                _ => {}
            }
            // Past the body and the checksum that closes the chunk, wherever that leaves the
            // reader: seeking rather than reading is the point of measuring a page this way.
            r.seek(SeekFrom::Start(body + len + 4))?;
        }
        let (width, height, bit_depth, color, interlace) = head.ok_or_else(not_png)?;
        let colors = match color {
            0 => 1,
            2 => 3,
            _ => return Err(not_png()),
        };
        if interlace != 0 || total == 0 {
            return Err(not_png());
        }
        let (at, chunk) = first.ok_or_else(not_png)?;
        r.seek(SeekFrom::Start(at))?;
        Ok(Idat {
            r,
            width,
            height,
            colors,
            bit_depth,
            dpi,
            len: total,
            left: total,
            chunk,
        })
    }
}

impl<R: Read + Seek> Read for Idat<R> {
    /// The rows, chunk after chunk. A page whose chunks run out before the length measured at
    /// `open` ends the copy with an error rather than with the hole, because a `/Length` that
    /// lies is a broken cross-reference table.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        while self.chunk == 0 {
            let mut head = [0u8; 8];
            self.r.read_exact(&mut head)?;
            let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as u64;
            match &head[4..8] {
                b"IDAT" => self.chunk = len,
                b"IEND" => {
                    self.left = 0;
                    return Ok(0);
                }
                _ => {
                    self.r.seek(SeekFrom::Current(len as i64 + 4))?;
                }
            }
        }
        let want = (self.chunk as usize).min(buf.len());
        let got = self.r.read(&mut buf[..want])?;
        self.chunk -= got as u64;
        self.left -= got as u64;
        // The checksum that closes a chunk sits between its last payload byte and the next
        // header, so it is walked past as soon as the body runs out rather than being read as
        // one — which is how a page in more than one chunk comes out as one stream.
        if self.chunk == 0 && self.left > 0 {
            self.r.seek(SeekFrom::Current(4))?;
        }
        Ok(got)
    }
}

/// A refusal from the PNG layer is about the picture, so it says which picture it
/// was given rather than leaving a bare library message. A refusal that is really
/// the socket closing stays what it is: the client went away, not the scan.
fn refused(e: EncodingError, geom: Geometry) -> io::Error {
    match e {
        EncodingError::IoError(e) => e,
        e => io::Error::other(format!(
            "cannot write the {}x{} {:#?} page: {e}",
            geom.width,
            geom.height.unwrap_or(0),
            geom.format
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::Geometry;
    use std::io::Cursor;

    /// Read a page back with the same library: the only honest check that what
    /// went out is a PNG of the picture that was claimed.
    fn decode(bytes: &[u8]) -> (u32, u32, ColorType, BitDepth, PixelDimensions, Vec<u8>) {
        let mut reader = png::Decoder::new(Cursor::new(bytes))
            .read_info()
            .expect("not a PNG");
        let info = reader.info();
        let (width, height, color, depth, dims) = (
            info.width,
            info.height,
            info.color_type,
            info.bit_depth,
            info.pixel_dims.expect("no pHYs chunk"),
        );
        let mut out = vec![0; info.raw_bytes()];
        let written = reader.next_frame(&mut out).expect("bad image data");
        out.truncate(written.buffer_size());
        (width, height, color, depth, dims, out)
    }

    fn encode_rows(rows: &[&[u8]], width: u32, format: Format, dpi: u16) -> Vec<u8> {
        let joined: Vec<u8> = rows.iter().flat_map(|r| r.iter().copied()).collect();
        let geom = Geometry::new(
            width,
            rows.len() as i32,
            format,
            (joined.len() / rows.len()) as i32,
        );
        let mut raster = Raster::new(Cursor::new(joined), geom);
        let mut out = Vec::new();
        let written = encode(&mut out, &mut raster, dpi).unwrap();
        assert_eq!(written as usize, rows.len());
        out
    }

    #[test]
    fn a_greyscale_page_round_trips() {
        let bytes = encode_rows(&[&[0, 128, 255, 7], &[1, 2, 3, 4]], 4, Format::Gray8, 300);
        let (w, h, color, depth, dims, pixels) = decode(&bytes);
        assert_eq!((w, h), (4, 2));
        assert_eq!((color, depth), (ColorType::Grayscale, BitDepth::Eight));
        assert_eq!(pixels, vec![0, 128, 255, 7, 1, 2, 3, 4]);
        // 300 dpi is 11811 pixels per metre, which is what makes the page A4.
        assert_eq!((dims.xppu, dims.yppu), (11811, 11811));
        assert_eq!(dims.unit, Unit::Meter);
    }

    /// The stream a PDF wants is this file's own, and nothing else about it: a PNG rebuilt
    /// around the bytes `samples` hands over gives the picture back, which is the only check
    /// that the `IDAT` payloads came out in order with the row geometry the stream was made
    /// of — a PDF cannot be re-read here, but a PNG can.
    #[test]
    fn the_rows_a_pdf_wants_are_this_file_s_own_stream() {
        let bytes = encode_rows(&[&[0, 128, 255, 7], &[1, 2, 3, 4]], 4, Format::Gray8, 300);
        let page = samples(&bytes).expect("a PNG written here");
        assert_eq!((page.width, page.height), (4, 2));
        assert_eq!((page.colors, page.bit_depth), (1, 8));
        let mut again = Vec::new();
        again.extend(SIGNATURE);
        let mut ihdr = Vec::new();
        ihdr.extend(page.width.to_be_bytes());
        ihdr.extend(page.height.to_be_bytes());
        // 8-bit grey, no interlace, no filter method beyond the one every PNG has.
        ihdr.extend([page.bit_depth, 0, 0, 0, 0]);
        chunk(&mut again, b"IHDR", &ihdr);
        chunk(&mut again, b"IDAT", &page.data);
        chunk(&mut again, b"IEND", &[]);
        // Read with the same library the real encoder uses, rather than through `decode`,
        // which asks for the `pHYs` this reconstruction has no reason to carry.
        let mut reader = png::Decoder::new(Cursor::new(&again))
            .read_info()
            .expect("the rebuilt page is a PNG");
        let info = reader.info();
        assert_eq!(
            (info.color_type, info.bit_depth),
            (ColorType::Grayscale, BitDepth::Eight)
        );
        let mut pixels = vec![0; info.raw_bytes()];
        let written = reader
            .next_frame(&mut pixels)
            .expect("the stream samples handed over is the whole page");
        // `raw_bytes` counts the filter byte every row carries, which the decoder
        // consumes rather than hands back.
        pixels.truncate(written.buffer_size());
        assert_eq!(pixels, vec![0, 128, 255, 7, 1, 2, 3, 4]);

        // A file that is not one of ours is refused rather than described.
        assert!(samples(b"not a png at all").is_none());
    }

    /// A chunk is length, type, body, and the checksum that closes it.
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(kind);
        out.extend(body);
        out.extend(crc32(kind, body).to_be_bytes());
    }

    /// The rows a batch's document is made of have to come out of files, and a file is not a
    /// buffer: `Idat` measures a page by walking its chunks, then yields the same bytes
    /// `samples` hands over. Split into two `IDAT` chunks here because a 4×2 page is one, and a
    /// chunk boundary in the middle of the zlib stream is the case a one-chunk reader gets wrong.
    #[test]
    fn a_page_on_disk_yields_its_rows_and_nothing_else() {
        let bytes = encode_rows(&[&[0, 128, 255, 7], &[1, 2, 3, 4]], 4, Format::Gray8, 300);
        let page = samples(&bytes).expect("a PNG written here");
        // The file as the encoder left it says how big its pixels are, which a merged page has
        // to keep: `pHYs` is pixels per metre, and 11811 of them is the 300 dpi it was scanned
        // at. The reconstruction below has no such chunk to find, so it is checked here.
        assert_eq!(Idat::open(Cursor::new(bytes.clone())).unwrap().dpi, 300);
        let split = page.data.len() / 2;
        let mut framed = Vec::new();
        framed.extend(SIGNATURE);
        let mut ihdr = Vec::new();
        ihdr.extend(page.width.to_be_bytes());
        ihdr.extend(page.height.to_be_bytes());
        ihdr.extend([page.bit_depth, 0, 0, 0, 0]);
        chunk(&mut framed, b"IHDR", &ihdr);
        chunk(&mut framed, b"IDAT", &page.data[..split]);
        chunk(&mut framed, b"IDAT", &page.data[split..]);
        chunk(&mut framed, b"IEND", &[]);

        let mut idat = Idat::open(Cursor::new(framed.clone())).expect("the same page, chunked twice");
        assert_eq!((idat.width, idat.height), (4, 2));
        assert_eq!((idat.colors, idat.bit_depth), (1, 8));
        assert_eq!(idat.len, page.data.len() as u64, "the /Length the PDF states");
        let mut rows = Vec::new();
        idat.read_to_end(&mut rows).unwrap();
        assert_eq!(rows, page.data.to_vec(), "the payloads in order, framing aside");
        // A second read of the exhausted stream is nothing rather than a hang.
        assert_eq!(idat.read_to_end(&mut rows).unwrap(), 0);

        // A page this module did not write is refused at the measurement, not copied as one:
        // alpha, a palette, Adam7 interlacing, and a file with no rows in it.
        for (color, interlace, idat) in [(6, 0, true), (0, 1, true), (3, 0, true), (0, 0, false)] {
            let mut file = Vec::new();
            file.extend(SIGNATURE);
            let mut ihdr = Vec::new();
            ihdr.extend(4u32.to_be_bytes());
            ihdr.extend(2u32.to_be_bytes());
            ihdr.extend([8, color, 0, 0, interlace]);
            chunk(&mut file, b"IHDR", &ihdr);
            if idat {
                chunk(&mut file, b"IDAT", &[1, 2, 3]);
            }
            chunk(&mut file, b"IEND", &[]);
            let Err(e) = Idat::open(Cursor::new(file)) else {
                panic!("color {color} interlace {interlace} idat {idat} was measured as a page");
            };
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{e}");
        }
    }

    /// PNG puts this after every chunk, over the type and the body; written out because a test
    /// that gets it wrong fails with a decoder's complaint rather than with the number.
    fn crc32(kind: &[u8; 4], body: &[u8]) -> u32 {
        let mut crc = !0u32;
        for byte in kind.iter().copied().chain(body.iter().copied()) {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    #[test]
    fn no_dpi_says_nothing_about_size() {
        let bytes = encode_rows(&[&[1, 2, 3, 4]], 4, Format::Gray8, 0);
        let reader = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
        assert!(reader.info().pixel_dims.is_none(), "no pHYs chunk was asked for");
    }

    #[test]
    fn lineart_keeps_its_eight_pixels_per_byte() {
        // 12 pixels wide, two bytes per row: the last four bits are padding that
        // must not become image.
        let bytes = encode_rows(&[&[0b1111_0000, 0b1010_0000], &[0x0F, 0x0F]], 12, Format::Mono1, 0);
        let mut reader = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
        let info = reader.info();
        assert_eq!((info.width, info.height), (12, 2));
        assert_eq!(info.color_type, ColorType::Grayscale);
        assert_eq!(info.bit_depth, BitDepth::One);
        let mut out = vec![0; 4];
        reader.next_frame(&mut out).unwrap();
        assert_eq!(out, vec![0b1111_0000, 0b1010_0000, 0x0F, 0x0F]);
    }

    #[test]
    fn colour_survives_three_channels() {
        let bytes = encode_rows(
            &[&[255, 0, 0, 0, 255, 0], &[0, 0, 255, 255, 255, 255]],
            2,
            Format::Rgb8,
            150,
        );
        let mut reader = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
        assert_eq!(reader.info().color_type, ColorType::Rgb);
        assert_eq!(reader.info().bit_depth, BitDepth::Eight);
        let mut out = vec![0; 12];
        reader.next_frame(&mut out).unwrap();
        assert_eq!(out, vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
    }

    #[test]
    fn sixteen_bit_samples_are_not_thrown_away() {
        // One grey pixel, two bytes, big end first: the pair must come back whole.
        let bytes = encode_rows(&[&[0x12, 0x34]], 1, Format::Gray16, 0);
        let mut reader = png::Decoder::new(Cursor::new(&bytes)).read_info().unwrap();
        assert_eq!(reader.info().bit_depth, BitDepth::Sixteen);
        let mut out = vec![0; 2];
        reader.next_frame(&mut out).unwrap();
        assert_eq!(out, vec![0x12, 0x34]);
    }

    #[test]
    fn a_flat_page_compresses_to_nothing_much() {
        // The claim behind adaptive filtering: 300 identical rows of a scan area
        // must not cost 300 rows of bytes.
        let row = vec![255u8; 1700];
        let rows: Vec<&[u8]> = std::iter::repeat(row.as_slice()).take(300).collect();
        let bytes = encode_rows(&rows, 1700, Format::Gray8, 300);
        assert!(bytes.len() < 300 * 1700 / 20, "{} bytes", bytes.len());
    }

    #[test]
    fn a_height_that_was_never_said_is_counted_and_written() {
        let geom = Geometry::new(4, -1, Format::Gray8, 4);
        let mut raster = Raster::new(Cursor::new(vec![1u8, 2, 3, 4, 5, 6, 7, 8]), geom);
        let mut out = Vec::new();
        assert_eq!(encode(&mut out, &mut raster, 0).unwrap(), 2);
        let reader = png::Decoder::new(Cursor::new(&out)).read_info().unwrap();
        assert_eq!((reader.info().width, reader.info().height), (4, 2));
    }

    #[test]
    fn a_page_that_never_arrived_is_an_error_not_an_empty_image() {
        let geom = Geometry::new(4, -1, Format::Gray8, 4);
        let mut raster = Raster::new(Cursor::new(Vec::<u8>::new()), geom);
        let mut out = Vec::new();
        let e = encode(&mut out, &mut raster, 0).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof, "{e}");
    }

    #[test]
    fn a_page_shorter_than_the_header_promised_says_so() {
        // Height 3 claimed, 2 rows delivered and the boundary clean: the file
        // would otherwise be a PNG whose bottom third has never been written.
        let geom = Geometry::new(4, 3, Format::Gray8, 4);
        let mut raster = Raster::new(Cursor::new(vec![9u8; 8]), geom);
        let mut out = Vec::new();
        let e = encode(&mut out, &mut raster, 0).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof, "{e}");
        assert!(e.to_string().contains("2 rows of the 3"), "{e}");
    }
}
