//! JPEG encoding of one scanned page.
//!
//! JPEG is what an eSCL client asks for by default, and it is the format that has
//! to be told the height before a byte of picture exists — the start-of-frame
//! segment carries it. A scan whose `lines` the backend never said therefore has
//! to be held in memory to be counted, which is the reason [`crate::raster`] keeps
//! a streaming path at all.
//!
//! Beyond that header JPEG is the friendlier of the two formats: the encoder wants
//! one row at a time, in order, so a page leaves this module the moment it arrives
//! from the scanner.

use crate::raster::{no_data, Format, Geometry, Raster};
use jpeg_encoder::{Density, EncodingError, Encoder, ImageBuffer, JpegColorType};
use std::cell::{Cell, RefCell};
use std::io::{self, Cursor, Read, Write};

/// A page as JPEG, written as it is read. Returns the number of rows that went in.
///
/// `quality` is the libjpeg scale, 1..=100; 85 is what a client means by a document
/// scan. `dpi` goes into the JFIF density so the page prints at its paper size
/// rather than at one pixel per dot.
///
/// The encoder is left on its default sampling and single non-progressive scan,
/// which is what keeps this a stream: 4:2:0 below quality 90 and 4:4:4 above, both
/// written in one interleaved pass over the rows. Progressive encoding and the
/// sampling factors that force the sequential path read the image once per
/// component, and rows the scanner has already sent cannot be read again.
pub fn encode<W: Write, R: Read>(
    w: W,
    raster: &mut Raster<R>,
    quality: u8,
    dpi: u16,
) -> io::Result<u32> {
    let geom = raster.geometry();
    let Some(height) = geom.height else {
        return buffered(w, raster, quality, dpi);
    };
    if geom.width > u32::from(u16::MAX) || height > u32::from(u16::MAX) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "a {}x{} page is too large for JPEG, which caps a side at {}",
                geom.width,
                height,
                u16::MAX
            ),
        ));
    }

    let failed = RefCell::new(None);
    let mut enc = Encoder::new(w, quality.clamp(1, 100));
    if dpi > 0 {
        enc.set_density(Density::Inch { x: dpi, y: dpi });
    }
    enc.encode_image(Feed {
        raster: RefCell::new(raster),
        geom,
        failed: &failed,
        next: Cell::new(0),
        cached: RefCell::new([Vec::new(), Vec::new(), Vec::new()]),
        cached_y: Cell::new(u32::MAX),
    })
    .map_err(|e| match e {
        EncodingError::IoError(e) => e,
        e => io::Error::other(format!(
            "cannot write the {}x{} {:#?} page as JPEG: {e}",
            geom.width, height, geom.format
        )),
    })?;
    // The feed could not report a failed read through the encoder, so the row that
    // was not there waits here for the frame to be finished.
    match failed.into_inner() {
        Some(e) => Err(e),
        None => Ok(raster.rows()),
    }
}

/// The unsaid-height case, which for JPEG is unavoidable: the height is in the
/// header, so the page has to be counted before anything is written.
fn buffered<W: Write, R: Read>(
    w: W,
    raster: &mut Raster<R>,
    quality: u8,
    dpi: u16,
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
    encode(w, &mut Raster::new(Cursor::new(page), counted), quality, dpi)
}

/// The raster wearing the trait the encoder reads rows through.
///
/// `fill_buffers` takes `&self`, so the state that row reassembly needs lives
/// behind cells. It also cannot fail, which is why a failure has to be remembered
/// and reported once the encoder is done — while still handing out rows of the
/// right length, because the library indexes into them by the band it was promised.
struct Feed<'a, R> {
    raster: RefCell<&'a mut Raster<R>>,
    geom: Geometry,
    failed: &'a RefCell<Option<io::Error>>,
    /// Rows the raster has handed out, which is the next one it will give.
    next: Cell<u32>,
    /// The row last converted, and which row that was: the encoder repeats the
    /// bottom row to finish an MCU band, and that repeat must not cost a read.
    cached: RefCell<[Vec<u8>; 3]>,
    cached_y: Cell<u32>,
}

impl<R: Read> Feed<'_, R> {
    fn fail(&self, e: io::Error) {
        let mut slot = self.failed.borrow_mut();
        if slot.is_none() {
            *slot = Some(e);
        }
    }

    /// One row from the raster, converted into what the encoder wants.
    fn load(&self, y: u32) -> io::Result<()> {
        if y != self.next.get() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the encoder wanted row {y} but the scan is at row {}",
                    self.next.get()
                ),
            ));
        }
        let mut row = Vec::new();
        if !self.raster.borrow_mut().next_row(&mut row)? {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "the scan gave {y} rows of the {} it promised",
                    self.geom.height.unwrap_or(0)
                ),
            ));
        }
        let mut out = [Vec::new(), Vec::new(), Vec::new()];
        samples(self.geom, &row, &mut out);
        *self.cached.borrow_mut() = out;
        self.next.set(y + 1);
        self.cached_y.set(y);
        Ok(())
    }
}

impl<R: Read> ImageBuffer for Feed<'_, R> {
    fn get_jpeg_color_type(&self) -> JpegColorType {
        match self.geom.format {
            Format::Rgb8 | Format::Rgb16 => JpegColorType::Ycbcr,
            _ => JpegColorType::Luma,
        }
    }

    fn width(&self) -> u16 {
        self.geom.width as u16
    }

    fn height(&self) -> u16 {
        self.geom.height.unwrap_or(0) as u16
    }

    fn fill_buffers(&self, y: u16, buffers: &mut [Vec<u8>; 4]) {
        if self.failed.borrow().is_none() && u32::from(y) != self.cached_y.get() {
            if let Err(e) = self.load(u32::from(y)) {
                self.fail(e);
            }
        }
        if self.failed.borrow().is_some() {
            blank(self.geom, buffers);
            return;
        }
        let cached = self.cached.borrow();
        buffers[0].extend_from_slice(&cached[0]);
        if is_color(self.geom.format) {
            buffers[1].extend_from_slice(&cached[1]);
            buffers[2].extend_from_slice(&cached[2]);
        }
    }
}

/// What a JPEG says its own picture is: the size and sample count from the
/// start-of-frame segment, the dpi from the JFIF density — none of it from the pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// 1 for a grey or lineart page, 3 for a colour one.
    pub components: u8,
    /// Dots per inch, or 0 when the file states no density — a JFIF-less JPEG, or one
    /// whose density is a ratio with no unit.
    pub dpi: u16,
}

/// The frame of an encoded JPEG, read from the head of it.
///
/// `None` is a file that is not a JPEG or whose start-of-frame never arrived. Every
/// encoder here writes one inside the first hundred bytes, so a missing one is a
/// truncated file rather than an unusual one.
///
/// PDF needs it because a page that is already encoded goes into a document as the
/// bytes it is, and the only facts a document adds around those bytes are the ones in
/// here: size, colourspace, and how big a pixel is on paper.
pub fn header(head: &[u8]) -> Option<Frame> {
    if head.len() < 2 || head[0] != 0xFF || head[1] != 0xD8 {
        return None;
    }
    let mut dpi = 0u16;
    let mut at = 2usize;
    while at + 4 <= head.len() {
        if head[at] != 0xFF {
            // Every segment starts with a fill byte, so a length that landed anywhere
            // else is a miscount. Reading the noise as a size is the worse answer.
            return None;
        }
        let marker = head[at + 1];
        if marker == 0xFF {
            at += 1;
            continue;
        }
        // Markers with no segment: fill, restart, and the two that bracket the file.
        if marker == 0x01 || marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) {
            at += 2;
            continue;
        }
        let len = usize::from(u16::from_be_bytes([head[at + 2], head[at + 3]]));
        if len < 2 {
            return None;
        }
        let body = at + 4;
        if body + len.saturating_sub(2) > head.len() {
            return None;
        }
        if marker == 0xE0 && head[body..].starts_with(b"JFIF\0") && len >= 14 {
            // Past the identifier and the two version bytes, which are not a density.
            dpi = density(&head[body + 7..]);
        }
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            if body + 6 > head.len() {
                return None;
            }
            return Some(Frame {
                height: u32::from(u16::from_be_bytes([head[body + 1], head[body + 2]])),
                width: u32::from(u16::from_be_bytes([head[body + 3], head[body + 4]])),
                components: head[body + 5],
                dpi,
            });
        }
        at += 2 + len;
    }
    None
}

/// JFIF's density: 1 is dots per inch, 2 is dots per centimetre, and 0 is an aspect
/// ratio with no claim about size at all.
fn density(fields: &[u8]) -> u16 {
    let (unit, x) = (fields[0], u16::from_be_bytes([fields[1], fields[2]]));
    match unit {
        1 => x,
        // A centimetre is not an inch, and a page measured in the first is printed at
        // the second: 300 dots per cm is 762 per inch.
        2 => ((f64::from(x) * 2.54).round() as u32).min(u32::from(u16::MAX)) as u16,
        _ => 0,
    }
}

/// Does this format have colour to throw away? JPEG's chroma planes only exist for
/// the formats that do.
fn is_color(format: Format) -> bool {
    matches!(format, Format::Rgb8 | Format::Rgb16)
}

/// Samples of one row as the encoder wants them: luma in the first buffer, and for
/// colour the three YCbCr planes. JPEG has no more than eight bits, so the high
/// byte of a 16-bit sample is the answer — keeping it leaves a gradient monotonic,
/// which rounding or dividing would not.
///
/// The width bounds the result because the raster's stride can be wider than the
/// picture: the encoder counts samples by the width in the header, and samples past
/// it would shift every row that follows.
fn samples(geom: Geometry, row: &[u8], out: &mut [Vec<u8>; 3]) {
    let width = usize::try_from(geom.width).unwrap_or(0);
    match geom.format {
        Format::Mono1 => {
            // SANE's convention is that a set bit is ink, and JPEG has no 1-bit
            // mode, so a lineart page becomes full-width black and white samples.
            out[0].reserve(width);
            for byte in row {
                for bit in (0..8).rev() {
                    if out[0].len() == width {
                        return;
                    }
                    out[0].push(if byte & (1 << bit) != 0 { 0 } else { 255 });
                }
            }
        }
        Format::Gray8 => out[0].extend(row.iter().take(width).copied()),
        Format::Gray16 => out[0].extend(row.iter().step_by(2).take(width).copied()),
        Format::Rgb8 => planes(row, width, out),
        Format::Rgb16 => {
            let bytes: Vec<u8> = row.iter().step_by(2).copied().collect();
            planes(&bytes, width, out);
        }
    }
}

/// Interleaved eight-bit samples to planar YCbCr, through the same conversion the
/// library uses for its own whole-buffer path.
fn planes(samples: &[u8], width: usize, out: &mut [Vec<u8>; 3]) {
    out[0].reserve(width);
    out[1].reserve(width);
    out[2].reserve(width);
    for px in samples.chunks_exact(3).take(width) {
        let (y, cb, cr) = jpeg_encoder::rgb_to_ycbcr(px[0], px[1], px[2]);
        out[0].push(y);
        out[1].push(cb);
        out[2].push(cr);
    }
}

/// Rows of the length the encoder expects and nothing in them, so that a page
/// which failed halfway through still leaves the library whole bands to index.
fn blank(geom: Geometry, buffers: &mut [Vec<u8>; 4]) {
    let width = usize::try_from(geom.width).unwrap_or(0);
    buffers[0].resize(buffers[0].len() + width, 0);
    if is_color(geom.format) {
        buffers[1].resize(buffers[1].len() + width, 128);
        buffers[2].resize(buffers[2].len() + width, 128);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::Geometry;
    use jpeg_encoder::ColorType;

    fn raster(bytes: Vec<u8>, width: u32, height: i32, format: Format) -> Raster<Cursor<Vec<u8>>> {
        let stride = format.row_bytes(width) as i32;
        Raster::new(Cursor::new(bytes), Geometry::new(width, height, format, stride))
    }

    fn stream(bytes: Vec<u8>, width: u32, height: i32, format: Format, quality: u8) -> Vec<u8> {
        let mut r = raster(bytes, width, height, format);
        let mut out = Vec::new();
        let rows = encode(&mut out, &mut r, quality, 300).unwrap();
        assert_eq!(rows as i32, height);
        out
    }

    /// The library's own whole-buffer path, which is the only check available on
    /// what the row feed produces: the same samples in have to give the same bytes
    /// out, or one of the two is wrong about the picture.
    fn whole(page: &[u8], width: u16, height: u16, color: ColorType, quality: u8) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = Encoder::new(&mut out, quality);
        enc.set_density(Density::Inch { x: 300, y: 300 });
        enc.encode(page, width, height, color).unwrap();
        out
    }

    /// What the start-of-frame segment promises: height, width, components. It is
    /// written before any picture, which is the whole reason an unsaid height has
    /// to be counted first.
    fn frame(bytes: &[u8]) -> (u16, u16, u8) {
        let at = bytes
            .windows(2)
            .position(|w| w == [0xFF, 0xC0])
            .expect("no start-of-frame segment");
        (
            u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]),
            u16::from_be_bytes([bytes[at + 7], bytes[at + 8]]),
            bytes[at + 9],
        )
    }

    /// The JFIF density, which is where the dpi of the scan lives.
    fn density(bytes: &[u8]) -> (u8, u16, u16) {
        let at = bytes.windows(5).position(|w| w == b"JFIF\0").expect("no JFIF");
        (
            bytes[at + 7],
            u16::from_be_bytes([bytes[at + 8], bytes[at + 9]]),
            u16::from_be_bytes([bytes[at + 10], bytes[at + 11]]),
        )
    }

    #[test]
    fn a_streamed_grey_page_matches_the_same_page_whole() {
        let page: Vec<u8> = (0..64u8).map(|i| i.wrapping_mul(7)).collect();
        let got = stream(page.clone(), 8, 8, Format::Gray8, 85);
        assert_eq!(got, whole(&page, 8, 8, ColorType::Luma, 85));
        assert!(got.starts_with(&[0xFF, 0xD8]) && got.ends_with(&[0xFF, 0xD9]));
        assert_eq!(frame(&got), (8, 8, 1), "one component is a grey page");
    }

    #[test]
    fn a_streamed_colour_page_matches_the_same_page_whole() {
        let page: Vec<u8> = (0..8 * 8 * 3).map(|i| (i % 256) as u8).collect();
        let got = stream(page.clone(), 8, 8, Format::Rgb8, 90);
        assert_eq!(got, whole(&page, 8, 8, ColorType::Rgb, 90));
        // Three components, which is what tells a viewer the page is colour.
        assert_eq!(frame(&got), (8, 8, 3));
    }

    #[test]
    fn sixteen_bits_are_their_own_high_byte() {
        // The rule the PNG path does not need and this one does: 16-bit samples
        // arrive big-endian and JPEG keeps eight bits of each.
        let wide: Vec<u8> = (0..8u8).flat_map(|i| [i, 255 - i]).collect();
        let narrow: Vec<u8> = (0..8u8).collect();
        assert_eq!(
            stream(wide, 8, 1, Format::Gray16, 85),
            whole(&narrow, 8, 1, ColorType::Luma, 85)
        );
    }

    #[test]
    fn a_lineart_page_becomes_black_and_white_samples() {
        // 0b1010_1010: a set bit is ink, and ink is the dark end of a luma ramp.
        let expanded: Vec<u8> = (0..16u8).map(|i| if i % 2 == 0 { 0 } else { 255 }).collect();
        let got = stream(vec![0b1010_1010], 8, 1, Format::Mono1, 85);
        assert_eq!(got, whole(&expanded, 8, 1, ColorType::Luma, 85));
    }

    #[test]
    fn the_dpi_of_the_scan_survives_into_the_file() {
        let got = stream(vec![9u8; 64], 8, 8, Format::Gray8, 85);
        // Unit 1 is dots per inch, and 300 of them is what makes this A4 rather
        // than an eight-inch print of an eight-pixel test page.
        assert_eq!(density(&got), (1, 300, 300));
    }

    #[test]
    fn a_page_that_stops_before_its_height_says_so() {
        let mut r = raster(vec![3u8; 16], 8, 4, Format::Gray8);
        let mut out = Vec::new();
        let e = encode(&mut out, &mut r, 85, 0).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof, "{e}");
        assert!(e.to_string().contains("gave 2 rows of the 4"), "{e}");
    }

    #[test]
    fn a_height_that_was_never_said_is_counted_before_the_header() {
        let page: Vec<u8> = (0..48u8).collect();
        let mut r = raster(page.clone(), 8, -1, Format::Gray8);
        let mut out = Vec::new();
        assert_eq!(encode(&mut out, &mut r, 85, 0).unwrap(), 6);
        assert_eq!(frame(&out), (6, 8, 1), "the counted height went into the header");
    }

    #[test]
    fn a_page_wider_than_jpeg_allows_is_refused_before_anything_is_written() {
        let mut r = raster(Vec::new(), u32::from(u16::MAX) + 1, 2, Format::Gray8);
        let mut out = Vec::new();
        let e = encode(&mut out, &mut r, 85, 0).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{e}");
        assert!(out.is_empty(), "the refusal came after the header");
    }

    /// A page that is already encoded has to say its own size and its own dpi to whatever
    /// carries it next, and the only places a JPEG writes them are its start-of-frame and
    /// its JFIF density. Read by the offsets the local helper above reads, so the two
    /// cannot agree by accident.
    #[test]
    fn a_jpeg_holds_its_own_size_sample_count_and_dpi() {
        let grey = stream(vec![0x80u8; 120 * 90], 120, 90, Format::Gray8, 85);
        assert_eq!(
            header(&grey),
            Some(Frame { width: 120, height: 90, components: 1, dpi: 300 }),
        );
        let rgb = stream(vec![0x40u8; 64 * 48 * 3], 64, 48, Format::Rgb8, 85);
        assert_eq!(
            header(&rgb),
            Some(Frame { width: 64, height: 48, components: 3, dpi: 300 }),
        );

        // A page scanned without a dpi claim: the size is still there, the size of a
        // pixel is not, and a document that invented one would be lying about paper.
        let blind = stream(vec![0x80u8; 120 * 90], 120, 90, Format::Gray8, 85);
        let mut r = raster(vec![0x80u8; 120 * 90], 120, 90, Format::Gray8);
        let mut out = Vec::new();
        assert_eq!(encode(&mut out, &mut r, 85, 0).unwrap(), 90);
        assert_eq!(
            header(&out),
            Some(Frame { width: 120, height: 90, components: 1, dpi: 0 }),
        );
        assert!(header(&blind).unwrap().dpi > 0, "the fixture needs a density");

        // Not a JPEG, and a JPEG stopped before it said anything: neither answers with a
        // size a viewer would then draw.
        assert_eq!(header(b"\x89PNG\r\n\x1a\nsome more bytes"), None);
        assert_eq!(header(&grey[..16]), None, "the frame is behind the JFIF head");
    }
}
