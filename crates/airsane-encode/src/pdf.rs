//! PDF as a container for scanned pages.
//!
//! A scanner's PDF is not a document that was typeset; it is a page-sized frame
//! around an image the scanner already made, and PDF is the one format Windows'
//! and Mopria's clients pick when the user presses "save as PDF". So this writes
//! the smallest thing that is still a valid PDF: a catalog, a page tree, and per
//! page a content stream that draws one image XObject — a `DCTDecode` one holding a
//! JPEG, or a `FlateDecode` one holding a PNG's own zlib rows, either way the bytes
//! going into the file untouched with no re-encode and no decode of what the encoder
//! just produced.
//!
//! One consequence is worth stating because it surprises people reading a hex
//! dump: `/Length` and the xref offsets have to be exact, so a page cannot be
//! streamed the way PNG's IDAT chunks can. What has to be exact is the *count* rather
//! than the bytes, though: [`encode`] holds a page because its caller already has it in
//! memory, and [`merge`] copies one it was handed as a reader, a buffer at a time, which
//! is how a batch filed as separate JPEGs becomes one document without anything being
//! decoded or squeezed twice.

use std::io::{self, Cursor, Read, Write};

/// One page: a JPEG and the facts a viewer needs to put it back at the size it
/// was scanned at.
#[derive(Debug, Clone)]
pub struct Image {
    /// The encoded page, as it goes into the file.
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Samples per pixel of that JPEG: 1 for a grey or lineart scan, 3 for colour.
    /// Anything else is a mismatch between the encoder and the caller, and PDF has
    /// no colourspace to say it with.
    pub components: u8,
}

/// Objects a page costs: the page itself, its image, and the content stream that
/// draws the image onto it.
const OBJECTS_PER_PAGE: usize = 3;

/// Pages written as one document. Returns the number of pages that went in.
///
/// `dpi` sets the page size: a 2480-pixel page at 300 dpi is 595.2 points wide,
/// which is A4. A dpi of zero says nothing was known, and then a pixel is a point
/// — a page that prints too big, which is better than one that divides by zero.
pub fn encode<W: Write>(w: W, images: &[Image], dpi: u16) -> io::Result<u32> {
    let mut cursors: Vec<Cursor<&[u8]>> = images
        .iter()
        .map(|image| Cursor::new(image.jpeg.as_slice()))
        .collect();
    let mut pages = Vec::with_capacity(images.len());
    for (image, jpeg) in images.iter().zip(cursors.iter_mut()) {
        pages.push(Source {
            width: image.width,
            height: image.height,
            components: image.components,
            dpi: 0,
            len: image.jpeg.len() as u64,
            filter: Filter::Jpeg,
            body: jpeg,
        });
    }
    merge(w, &mut pages, dpi)
}

/// One page of a document, already encoded, wherever its bytes live.
///
/// This exists so that a batch filed page by page can become one PDF without any of
/// it being decoded and squeezed again: the point of a scanned PDF is that the page
/// inside it is the page the scanner made.
pub struct Source<'a> {
    pub width: u32,
    pub height: u32,
    pub components: u8,
    /// What this page was scanned at, or zero to be sized by the document's. A batch
    /// mixed from two resolutions prints each page at its own size this way, which is
    /// the only answer that does not shrink one of them.
    pub dpi: u16,
    /// Exact length of `body`. The `/Length` the file states is this number and the
    /// copy stops at it, so a length that lies produces a broken table rather than a
    /// warning.
    pub len: u64,
    /// How the bytes are already packed, which is what the dictionary has to say.
    pub filter: Filter,
    pub body: &'a mut dyn Read,
}

/// The two packings a scanned page arrives in.
///
/// PDF has no third one worth having: it cannot hold a TIFF, and a page that was not
/// squeezed by one of these has to be squeezed here, which is the thing this writer
/// exists to avoid.
#[derive(Clone, Copy)]
pub enum Filter {
    /// A JPEG, which goes in as `/DCTDecode` with its own header describing the rest.
    Jpeg,
    /// A PNG's zlib stream of filtered rows, which is what `/FlateDecode` with
    /// `/Predictor 15` asks for byte for byte — so a lossless page costs one encode,
    /// not a decode and an encode. The predictor works on whole rows of whole samples,
    /// hence the depth: 8 and 16 are what a scan arrives at.
    Png { bit_depth: u8 },
}

/// Pages that are already files, written as one document, one page in memory at a
/// time. Returns the number of pages that went in.
///
/// `dpi` is the size a page is given when it does not name its own.
pub fn merge<W: Write>(mut w: W, pages: &mut [Source<'_>], dpi: u16) -> io::Result<u32> {
    if pages.is_empty() {
        return Err(no_page("a PDF with no pages is not a file a viewer opens"));
    }
    // Checked before a byte is written: the caller is streaming this into a socket
    // whose status line is already sent, so a page this writer cannot describe has
    // to be refused while refusing is still possible.
    for (i, page) in pages.iter().enumerate() {
        if !matches!(page.components, 1 | 3) {
            return Err(no_page(format!(
                "page {} has {} samples per pixel; a PDF image is grey or RGB",
                i + 1,
                page.components
            )));
        }
        if let Filter::Png { bit_depth } = page.filter {
            if !matches!(bit_depth, 8 | 16) {
                return Err(no_page(format!(
                    "page {} is {} bits per sample; the PNG predictor works on whole samples",
                    i + 1,
                    bit_depth
                )));
            }
        }
    }
    let mut out = Out::new(&mut w);
    // The four high bytes after the version line say to any transport that this is
    // binary: without them, a gateway that "helpfully" normalises newlines corrupts
    // every offset in the table below.
    out.raw(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n")?;
    // Objects 1..3 are the catalog, the page tree and the description; every page
    // after that is a page, an image and a content stream, in that order.
    let first = 4usize;

    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", first + i * OBJECTS_PER_PAGE))
        .collect();
    out.object(1, "<< /Type /Catalog /Pages 2 0 R /Info 3 0 R >>")?;
    out.object(
        2,
        &format!(
            "<< /Type /Pages /Count {} /Kids [{}] >>",
            pages.len(),
            kids.join(" ")
        ),
    )?;
    out.object(
        3,
        &format!(
            "<< /Producer (airsand) /CreationDate (D:{}) >>",
            // A date to the minute, in UTC, which is the only form that does not
            // claim a timezone the box does not know.
            timestamp()
        ),
    )?;

    for (i, image) in pages.iter_mut().enumerate() {
        let colorspace = if image.components == 1 {
            "/DeviceGray"
        } else {
            "/DeviceRGB"
        };
        let at = first + i * OBJECTS_PER_PAGE;
        let (page, xobject, content) = (at, at + 1, at + 2);
        let named = if image.dpi == 0 { dpi } else { image.dpi };
        let scale = if named == 0 { 1.0 } else { 72.0 / f64::from(named) };
        let (pt_w, pt_h) = (
            f64::from(image.width) * scale,
            f64::from(image.height) * scale,
        );
        // The matrix scales the unit square the image occupies onto the page, so
        // the content stream is the same four lines whatever the resolution is.
        let stream = format!("q\n{pt_w:.2} 0 0 {pt_h:.2} 0 0 cm\n/Im0 Do\nQ\n");
        out.object(
            page,
            &format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pt_w:.2} {pt_h:.2}] \
                 /Resources << /XObject << /Im0 {xobject} 0 R >> /ProcSet [/PDF /ImageC] >> \
                 /Contents {content} 0 R >>"
            ),
        )?;
        out.stream(
            xobject,
            &match image.filter {
                // A JPEG carries its own depth and colourspace in its header, so the
                // dictionary only names the filter and the box it fills.
                Filter::Jpeg => format!(
                    "/Type /XObject /Subtype /Image /Width {} /Height {} \
                     /ColorSpace {colorspace} /BitsPerComponent 8 /Filter /DCTDecode",
                    image.width, image.height
                ),
                // A PNG's rows are the predictor's business: it has to be told how many
                // samples make a row, which is the one thing the zlib stream does not say.
                Filter::Png { bit_depth } => format!(
                    "/Type /XObject /Subtype /Image /Width {} /Height {} \
                     /ColorSpace {colorspace} /BitsPerComponent {bit_depth} /Filter /FlateDecode \
                     /DecodeParms << /Predictor 15 /Colors {} /BitsPerComponent {bit_depth} \
                     /Columns {} >>",
                    image.width, image.height, image.components, image.width
                ),
            },
            image.len,
            image.body,
        )?;
        out.stream_object(content, "", stream.as_bytes())?;
    }

    out.finish()?;
    Ok(pages.len() as u32)
}

/// The offsets, in order of object, and how far into the file we have written.
struct Out<W> {
    w: W,
    offset: usize,
    offsets: Vec<usize>,
}

impl<W: Write> Out<W> {
    fn new(w: W) -> Out<W> {
        Out {
            w,
            offset: 0,
            // Object 0 is the free head of the table and never written.
            offsets: vec![0],
        }
    }

    fn raw<T: AsRef<[u8]>>(&mut self, s: T) -> io::Result<()> {
        let bytes = s.as_ref();
        self.w.write_all(bytes)?;
        self.offset += bytes.len();
        Ok(())
    }

    /// A dictionary object, and the offset a later `startxref` has to name for it.
    fn object(&mut self, number: usize, body: &str) -> io::Result<()> {
        self.pad_to(number);
        self.offsets[number] = self.offset;
        self.raw(format!("{number} 0 obj\n{body}\nendobj\n"))
    }

    /// A stream body copied from somewhere else, `len` bytes of it, so a page that
    /// lives in a file goes into the document one buffer at a time. Nothing may sit
    /// between `stream\n` and the first byte of that body either, and the offset of the
    /// next object is only right if exactly `len` bytes were counted.
    fn stream(
        &mut self,
        number: usize,
        dict: &str,
        len: u64,
        source: &mut dyn Read,
    ) -> io::Result<()> {
        self.pad_to(number);
        self.offsets[number] = self.offset;
        let head = if dict.is_empty() {
            String::new()
        } else {
            format!("{dict} ")
        };
        self.raw(format!(
            "{number} 0 obj\n<< {head}/Length {len} >>\nstream\n"
        ))?;
        let mut buf = [0u8; 16 * 1024];
        let mut left = len;
        while left > 0 {
            let want = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
            let got = match source.read(&mut buf[..want]) {
                Ok(0) => 0,
                Ok(got) => got,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if got == 0 {
                return Err(no_page(format!(
                    "the page ended with {left} of its own bytes still missing"
                )));
            }
            self.raw(&buf[..got])?;
            left -= got as u64;
        }
        self.raw("\nendstream\nendobj\n")
    }

    /// A stream object: `dict` is what goes inside the angle brackets besides the
    /// `/Length` filled in from the body, and nothing may sit between `stream\n`
    /// and the first byte of that body.
    fn stream_object(&mut self, number: usize, dict: &str, body: &[u8]) -> io::Result<()> {
        self.pad_to(number);
        self.offsets[number] = self.offset;
        let head = if dict.is_empty() {
            String::new()
        } else {
            format!("{dict} ")
        };
        self.raw(format!(
            "{number} 0 obj\n<< {head}/Length {} >>\nstream\n",
            body.len()
        ))?;
        self.raw(body)?;
        self.raw("\nendstream\nendobj\n")
    }

    fn pad_to(&mut self, number: usize) {
        // Indexed by object number, so 0 stays free for the head of the table.
        while self.offsets.len() <= number {
            self.offsets.push(0);
        }
    }

    /// The cross-reference table, the trailer, and the pointer into both.
    fn finish(&mut self) -> io::Result<()> {
        let start = self.offset;
        let count = self.offsets.len();
        self.raw(format!("xref\n0 {count}\n"))?;
        // Twenty bytes each, and the trailing space before the newline is part of
        // that count rather than decoration.
        self.raw("0000000000 65535 f \n")?;
        for i in 1..count {
            self.raw(format!("{:010} 00000 n \n", self.offsets[i]))?;
        }
        self.raw(format!(
            "trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n"
        ))
    }
}

fn no_page(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason.into())
}

/// `D:YYYYMMDDHHmmSS+00'00'`, the date form the spec allows, from the clock the
/// box already has.
fn timestamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}{month:02}{day:02}{:02}{:02}{:02}+00'00'",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// Days since 1970-01-01 into a date, Howard Hinnant's `civil_from_days`.
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = i64::from(yoe) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JPEG-shaped blob: the encoder never looks inside, so the tests can either.
    fn jpeg(tag: u8, len: usize) -> Vec<u8> {
        let mut v = vec![0xff, 0xd8];
        v.extend((0..len).map(|i| tag.wrapping_add(i as u8)));
        v.extend([0xff, 0xd9]);
        v
    }

    fn page(width: u32, height: u32, components: u8) -> Image {
        Image {
            jpeg: jpeg(0x10, 64),
            width,
            height,
            components,
        }
    }

    fn written(pages: &[Image], dpi: u16) -> Vec<u8> {
        let mut out = Vec::new();
        assert_eq!(encode(&mut out, pages, dpi).unwrap(), pages.len() as u32);
        out
    }

    /// The table's entries, read back the way a viewer reads them: `startxref`
    /// names an offset, and each entry names one per object. Bytes rather than text
    /// throughout, because the file holds a JPEG and nobody promised it UTF-8.
    fn table(file: &[u8], pages: usize) -> Vec<usize> {
        let line_end = |at: usize| {
            file[at..]
                .iter()
                .position(|&b| b == b'\n')
                .map(|p| at + p)
                .unwrap()
        };
        assert!(file.ends_with(b"%%EOF\n"), "ends with %%EOF");
        let at = rfind(file, b"startxref\n").expect("a startxref") + b"startxref\n".len();
        let start: usize = std::str::from_utf8(&file[at..line_end(at)])
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            &file[start..start + 5],
            b"xref\n",
            "startxref points at the table"
        );
        let head = &file[start + 5..line_end(start + 5)];
        let mut parts = std::str::from_utf8(head).unwrap().split_whitespace();
        assert_eq!(parts.next(), Some("0"));
        let count: usize = parts.next().unwrap().parse().unwrap();
        assert_eq!(
            count,
            1 + 3 + pages * OBJECTS_PER_PAGE,
            "one entry per object, plus the free head the table always starts with"
        );

        let entries = start + 5 + head.len() + 1;
        assert_eq!(&file[entries..entries + 20], b"0000000000 65535 f \n");
        let mut offsets = Vec::new();
        for i in 1..count {
            let e = &file[entries + i * 20..][..20];
            // Twenty bytes: ten of offset, the generation, the in-use marker, and a
            // space before the newline that is part of the count rather than
            // decoration.
            assert_eq!(&e[10..11], b" ");
            assert_eq!(&e[11..16], b"00000");
            assert_eq!(&e[16..18], b" n");
            assert_eq!(&e[18..20], b" \n");
            let offset: usize = std::str::from_utf8(&e[..10]).unwrap().parse().unwrap();
            let expect = format!("{i} 0 obj");
            assert!(
                file[offset..].starts_with(expect.as_bytes()),
                "entry {i} points at {offset}, which is not `{expect}`"
            );
            offsets.push(offset);
        }
        let trailer = format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n");
        assert!(
            file[entries + count * 20..].starts_with(trailer.as_bytes()),
            "the trailer follows the table with nothing in between"
        );
        offsets
    }

    fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
        (0..=hay.len().saturating_sub(needle.len()))
            .rev()
            .find(|&i| &hay[i..i + needle.len()] == needle)
    }

    #[test]
    fn the_jpeg_goes_in_untouched_and_the_table_finds_it() {
        let body = jpeg(0xa7, 500);
        let pages = [Image {
            width: 1240,
            height: 1754,
            components: 3,
            jpeg: body.clone(),
        }];
        let file = written(&pages, 300);
        assert!(file.starts_with(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n"));
        assert!(
            file.windows(body.len()).any(|w| w == body),
            "the JPEG is not re-encoded"
        );
        assert!(String::from_utf8_lossy(&file)
            .contains(&format!("/Length {} >>\nstream\n", body.len())));
        assert_eq!(
            table(&file, 1).len(),
            6,
            "catalog, pages, info, page, image, content"
        );
    }

    /// Off-by-one in the table is invisible to a lenient viewer and fatal to a
    /// strict one, and it is the part a refactor of the writer breaks silently.
    #[test]
    fn every_offset_in_the_table_lands_on_its_object() {
        let pages = [page(800, 1200, 1), page(800, 1200, 1), page(800, 1200, 1)];
        let file = written(&pages, 200);
        let offsets = table(&file, pages.len());
        assert_eq!(offsets.len(), 3 + pages.len() * OBJECTS_PER_PAGE);
        let text = String::from_utf8_lossy(&file);
        assert!(text.contains("/Count 3 /Kids [4 0 R 7 0 R 10 0 R]"));
        assert_eq!(text.matches("/Type /XObject").count(), 3);
        assert_eq!(text.matches("/Type /Page ").count(), 3);
    }

    #[test]
    fn a_page_is_the_picture_at_the_size_it_was_scanned() {
        // 2480x3508 at 300 dpi is A4: 210.0mm x 297.0mm, which is 595.2 x 841.92pt.
        let file = written(&[page(2480, 3508, 1)], 300);
        let text = String::from_utf8_lossy(&file);
        assert!(text.contains("/MediaBox [0 0 595.20 841.92]"), "{text}");
        assert!(
            text.contains("595.20 0 0 841.92 0 0 cm"),
            "the content stream scales the image onto the page"
        );

        // 72 dpi is one point per pixel, and an unknown resolution falls back to
        // the same thing rather than to a zero-sized page.
        let at72 = String::from_utf8_lossy(&written(&[page(60, 80, 1)], 72)).into_owned();
        let unknown = String::from_utf8_lossy(&written(&[page(60, 80, 1)], 0)).into_owned();
        assert!(at72.contains("/MediaBox [0 0 60.00 80.00]"));
        assert!(
            unknown.contains("/MediaBox [0 0 60.00 80.00]"),
            "a scan that will not say its resolution prints big, not invisible"
        );
    }

    #[test]
    fn grey_and_rgb_are_the_only_two_pages_there_are() {
        let grey = String::from_utf8_lossy(&written(&[page(10, 10, 1)], 300)).into_owned();
        let rgb = String::from_utf8_lossy(&written(&[page(10, 10, 3)], 300)).into_owned();
        assert!(grey.contains("/ColorSpace /DeviceGray"));
        assert!(rgb.contains("/ColorSpace /DeviceRGB"));

        // A CMYK JPEG would need a colourspace this writer has never been given the
        // samples for, so it is refused instead of drawn as the wrong colours.
        let mut out = Vec::new();
        let e = encode(&mut out, &[page(10, 10, 4)], 300).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        assert!(out.is_empty(), "a refusal writes nothing to stream into");

        let e = encode(&mut Vec::new(), &[], 300).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
    }

    /// The clock is the only thing that may differ between a document written from
    /// memory and the same one written from readers.
    fn without_the_clock(file: &[u8]) -> Vec<u8> {
        let mut v = file.to_vec();
        if let Some(at) = v.windows(17).position(|w| w == b"/CreationDate (D:") {
            for b in &mut v[at + 17..at + 31] {
                *b = b'0';
            }
        }
        v
    }

    /// `encode` and `merge` are one writer with the bytes arriving two ways, so the two
    /// files have to be the same file. This is the check that keeps the refactor of the
    /// writer from being two writers.
    #[test]
    fn pages_read_from_a_writer_are_the_document_written_from_memory() {
        let pages = [page(800, 1200, 1), page(1240, 1754, 3), page(640, 480, 1)];
        let memory = written(&pages, 300);
        let mut cursors: Vec<Cursor<&[u8]>> = pages
            .iter()
            .map(|p| Cursor::new(p.jpeg.as_slice()))
            .collect();
        let mut sources = Vec::new();
        for (p, jpeg) in pages.iter().zip(cursors.iter_mut()) {
            sources.push(Source {
                width: p.width,
                height: p.height,
                components: p.components,
                dpi: 0,
                len: p.jpeg.len() as u64,
                filter: Filter::Jpeg,
                body: jpeg,
            });
        }
        let mut merged = Vec::new();
        assert_eq!(merge(&mut merged, &mut sources, 300).unwrap(), 3);
        assert_eq!(without_the_clock(&merged), without_the_clock(&memory));
    }

    /// Mixed sizes and both colourspaces in one document, which is a feeder holding
    /// letter and a receipt: every page keeps its own box and its own colourspace, and
    /// the table still finds all six objects per page.
    #[test]
    fn a_merged_document_holds_every_page_at_its_own_size() {
        let small = jpeg(0x11, 40);
        let big = jpeg(0x22, 900);
        let mut a = Cursor::new(small.as_slice());
        let mut b = Cursor::new(big.as_slice());
        let mut sources = vec![
            Source { width: 800, height: 1200, components: 1, dpi: 0, len: small.len() as u64, filter: Filter::Jpeg, body: &mut a },
            Source { width: 1240, height: 1754, components: 3, dpi: 0, len: big.len() as u64, filter: Filter::Jpeg, body: &mut b },
        ];
        let mut file = Vec::new();
        assert_eq!(merge(&mut file, &mut sources, 300).unwrap(), 2);
        let text = String::from_utf8_lossy(&file);
        assert!(text.contains("/Count 2 /Kids [4 0 R 7 0 R]"), "{text}");
        assert!(text.contains("/Width 800 /Height 1200"));
        assert!(text.contains("/Width 1240 /Height 1754"));
        assert!(text.contains("/ColorSpace /DeviceGray"));
        assert!(text.contains("/ColorSpace /DeviceRGB"));
        assert!(file.windows(big.len()).any(|w| w == big), "the 900-byte page went in whole");
        table(&file, 2);
    }

    /// A batch mixed from two resolutions is not printed at the first page's: the same
    /// 300 pixels are an inch wide at 300 dpi and two at 150. Taking one dpi for the
    /// whole document is what a viewer cannot undo afterwards.
    #[test]
    fn a_page_that_names_its_own_dpi_is_not_printed_at_the_document_s() {
        let body = jpeg(0x44, 40);
        let mut a = Cursor::new(body.as_slice());
        let mut b = Cursor::new(body.as_slice());
        let mut sources = vec![
            Source {
                width: 300,
                height: 100,
                components: 1,
                dpi: 300,
                len: body.len() as u64,
                filter: Filter::Jpeg,
                body: &mut a,
            },
            Source {
                width: 300,
                height: 100,
                components: 1,
                dpi: 150,
                len: body.len() as u64,
                filter: Filter::Jpeg,
                body: &mut b,
            },
        ];
        let mut file = Vec::new();
        assert_eq!(merge(&mut file, &mut sources, 300).unwrap(), 2);
        let text = String::from_utf8_lossy(&file);
        assert!(text.contains("/MediaBox [0 0 72.00 24.00]"), "{text}");
        assert!(text.contains("/MediaBox [0 0 144.00 48.00]"), "{text}");
        table(&file, 2);
    }

    /// A `/Length` that lies is not a page that came up short: it is a cross-reference
    /// table pointing at bytes that never existed, so the copy stops where the bytes did.
    #[test]
    fn a_page_shorter_than_it_claims_stops_the_document() {
        let body = jpeg(0x33, 20);
        let mut a = Cursor::new(body.as_slice());
        let mut sources = vec![Source {
            width: 10,
            height: 10,
            components: 1,
            dpi: 0,
            len: 4000,
            filter: Filter::Jpeg,
            body: &mut a,
        }];
        let mut file = Vec::new();
        let e = merge(&mut file, &mut sources, 300).unwrap_err();
        assert!(e.to_string().contains("missing"), "{e}");
        assert!(!file.ends_with(b"%%EOF\n"), "no trailer over a hole");

        // The refusal of a page the writer cannot describe still comes before a byte.
        let mut b = Cursor::new(body.as_slice());
        let mut wrong = vec![Source {
            width: 10,
            height: 10,
            components: 4,
            dpi: 0,
            len: body.len() as u64,
            filter: Filter::Jpeg,
            body: &mut b,
        }];
        let mut out = Vec::new();
        assert_eq!(merge(&mut out, &mut wrong, 300).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert!(out.is_empty(), "a refusal writes nothing to stream into");
    }

    /// The lossless page is a PNG's own stream, described rather than repacked:
    /// `/Predictor 15` *is* the PNG row filter, so the only thing the dictionary has to add
    /// is the geometry the zlib stream does not carry. A depth the predictor cannot address
    /// is refused before a byte, because a stream it misreads is a page of noise that opens
    /// without complaint.
    #[test]
    fn a_lossless_page_carries_the_png_s_own_stream_and_says_so() {
        let rows = [0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
        let mut body = Cursor::new(rows.as_slice());
        let mut sources = vec![Source {
            width: 4,
            height: 2,
            components: 3,
            dpi: 300,
            len: rows.len() as u64,
            filter: Filter::Png { bit_depth: 8 },
            body: &mut body,
        }];
        let mut file = Vec::new();
        assert_eq!(merge(&mut file, &mut sources, 300).unwrap(), 1);
        let text = String::from_utf8_lossy(&file);
        assert!(
            text.contains(
                "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode \
                 /DecodeParms << /Predictor 15 /Colors 3 /BitsPerComponent 8 /Columns 4 >>"
            ),
            "{text}"
        );
        assert!(
            file.windows(rows.len()).any(|w| w == rows),
            "the rows went in as they arrived"
        );
        table(&file, 1);

        let mut thin = Cursor::new(rows.as_slice());
        let mut wrong = vec![Source {
            width: 4,
            height: 2,
            components: 1,
            dpi: 0,
            len: rows.len() as u64,
            filter: Filter::Png { bit_depth: 4 },
            body: &mut thin,
        }];
        let mut out = Vec::new();
        assert_eq!(
            merge(&mut out, &mut wrong, 300).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(out.is_empty(), "a refusal writes nothing to stream into");
    }
}
