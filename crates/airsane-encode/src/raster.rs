//! Turning the bytes a scanner hands back into whole rows of picture.
//!
//! SANE reads arrive in chunks that have nothing to do with image geometry: the
//! L3210 answers a 1700-pixel colour line as 5100 bytes, a lineart line as 213
//! packed ones, and `sane_read` is free to stop anywhere in between. Everything
//! downstream — a PNG filter row, a JPEG MCU band — wants whole rows, so that
//! reassembly happens once, here, and nothing below it has to think about
//! fragment boundaries again.
//!
//! The crate deliberately knows SANE nothing: geometry is numbers and a format,
//! so a page can be encoded from a file, a socket or a test fixture as easily as
//! from a scanner.

use crate::filters::{Filter, Pipe};
use std::io::{self, Read};

/// How the samples of one row are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// One bit per pixel, eight pixels to a byte: a lineart scan. Whether a set
    /// bit is ink or paper is the backend's business, not this one's.
    Mono1,
    /// One byte per pixel.
    Gray8,
    /// Two bytes per pixel, big end first, as SANE's 16-bit frames arrive.
    Gray16,
    /// Three bytes per pixel.
    Rgb8,
    /// Six bytes per pixel.
    Rgb16,
}

impl Format {
    /// Bytes one row occupies before any line padding.
    pub fn row_bytes(self, width: u32) -> usize {
        let width = usize::try_from(width).unwrap_or(usize::MAX);
        match self {
            Format::Mono1 => width.div_ceil(8),
            Format::Gray8 => width,
            Format::Gray16 => width.saturating_mul(2),
            Format::Rgb8 => width.saturating_mul(3),
            Format::Rgb16 => width.saturating_mul(6),
        }
    }

    /// Samples across, which is the width a PNG header wants.
    pub fn channels(self) -> usize {
        match self {
            Format::Mono1 | Format::Gray8 | Format::Gray16 => 1,
            Format::Rgb8 | Format::Rgb16 => 3,
        }
    }

    pub fn bits_per_sample(self) -> u8 {
        match self {
            Format::Mono1 => 1,
            Format::Gray8 | Format::Rgb8 => 8,
            Format::Gray16 | Format::Rgb16 => 16,
        }
    }
}

/// One page: how wide it is, how tall if that is known, and how the rows are made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub width: u32,
    /// `None` is a backend that will not say how tall the page is until it ends.
    /// A JPEG needs the height in its header, so an unknown one is buffered.
    pub height: Option<u32>,
    pub format: Format,
    /// What the backend calls `bytes_per_line`: usually the same as
    /// [`Format::row_bytes`], occasionally padded, and sometimes a lie.
    pub stride: usize,
}

impl Geometry {
    /// A geometry as one straight from `SANE_Parameters`, taking the stride on
    /// faith when it is large enough to hold a row.
    pub fn new(width: u32, height: i32, format: Format, bytes_per_line: i32) -> Geometry {
        let natural = format.row_bytes(width);
        Geometry {
            width,
            height: if height > 0 { Some(height as u32) } else { None },
            format,
            stride: usize::try_from(bytes_per_line).unwrap_or(0).max(natural),
        }
    }

    pub fn row_bytes(&self) -> usize {
        self.format.row_bytes(self.width)
    }
}

/// Rows pulled from a byte source, one at a time, padding removed.
#[derive(Debug)]
pub struct Raster<R> {
    src: R,
    /// The page as it is handed out, which [`Raster::crop`] narrows.
    geom: Geometry,
    /// The page as it comes off the wire: a crop changes the picture, never the row
    /// length or the sample layout the source sends.
    wire: Geometry,
    /// Rows to read and throw away before the window starts.
    ahead: u32,
    /// Samples at the head of every row that belong to the glass rather than the page.
    aside: u32,
    /// Rows this page may hand out. Only a crop narrows it: a frame the device announced is
    /// not a promise it keeps, and an uncropped raster reads to the end of what arrives.
    cap: u32,
    /// Rows handed out so far, which is the height of an unknown-height page.
    rows: u32,
    /// Rows the filters were given, which runs ahead of `rows` by however many a filter is
    /// holding. Counted apart because a crop stops the *page*, and a blur must not pull the
    /// row below it off the wire to fill its window.
    pulled: u32,
    /// The source has answered with nothing, so there is no next row to be had.
    spent: bool,
    /// The filters the page was asked for, or `None` for a page that goes out as it arrived.
    pipe: Option<Pipe>,
    /// A short final row is a truncated page rather than a smaller image, so it
    /// is reported once and then forever: a caller that keeps asking must not
    /// loop to death on it.
    failed: bool,
    /// A second, much smaller copy of the page, filled by the same rows. `None` is
    /// a caller that has no use for one.
    tee: Option<Tee>,
    /// The same again at a second size, for a caller that has to show the page rather
    /// than list it. Kept apart from `tee` rather than put in a list because the two have
    /// different jobs and different qualities, and the one that is asked for is the route's
    /// decision rather than this type's.
    press: Option<Tee>,
    /// Every row of the page, whole and as it arrived, for a caller that has to run the
    /// filters over it again later. Held apart from the tees because it is the opposite
    /// bargain: they trade pixels for a size, and this one trades memory for the fact that
    /// a filter has not been applied yet.
    raw: Option<Vec<u8>>,
}

/// A page sampled on its way past, so a small picture of it exists without anybody
/// holding the page — there is no decoder in this project, so a thumbnail that was not
/// made while the pixels were here cannot be made afterwards.
///
/// Nearest neighbour, one row per `step` rows and one pixel per `step` columns, which
/// is the same shortcut upstream takes for the same purpose (`RasterProducer::setThumbnailProducer`,
/// sampling at `xResolution / 10`). Samples are kept eight-bit whatever the page was,
/// so a lineart or 16-bit page needs no second path through the encoder.
#[derive(Debug, Clone)]
struct Tee {
    /// Rows and columns skipped between two kept samples. Doubled whenever the buffer
    /// fills, so the picture gets coarser rather than bigger.
    step: u32,
    /// The longest side aimed at, and — times two — how many rows the buffer holds
    /// before halving. A page whose height nobody said can outrun any budget named at
    /// the start, and a feeder that will not stop is a real thing.
    max: u32,
    /// The thumbnail so far: `height` is the rows kept.
    geom: Geometry,
    samples: Vec<u8>,
    kept: u32,
}

impl Tee {
    fn of(page: Geometry, max: u32) -> Tee {
        let max = max.max(1);
        // When the height is known it takes part in the step, so the sample lands inside
        // `max` on both axes and never needs halving.
        let mut step = page.width.div_ceil(max).max(1);
        if let Some(tall) = page.height {
            step = step.max(tall.div_ceil(max).max(1));
        }
        let format = match page.format {
            Format::Mono1 | Format::Gray8 | Format::Gray16 => Format::Gray8,
            Format::Rgb8 | Format::Rgb16 => Format::Rgb8,
        };
        let wide = page.width.div_ceil(step).max(1);
        Tee {
            step,
            max,
            geom: Geometry {
                width: wide,
                height: Some(0),
                format,
                stride: format.row_bytes(wide),
            },
            samples: Vec::new(),
            kept: 0,
        }
    }

    /// Row `at` of the page, already trimmed to the page's own width.
    fn accept(&mut self, at: u32, row: &[u8], page: Geometry) {
        if at % self.step != 0 {
            return;
        }
        if self.kept >= self.max.saturating_mul(2) {
            self.halve();
        }
        let step = usize::try_from(self.step).unwrap_or(usize::MAX);
        match page.format {
            Format::Mono1 => {
                for x in (0..page.width as usize).step_by(step) {
                    // A set bit is ink, as in `jpeg::samples`.
                    self.samples
                        .push(if row[x / 8] & (128 >> (x % 8)) != 0 { 0 } else { 255 });
                }
            }
            // The high byte of a 16-bit sample, for the same reason the encoder takes it:
            // it keeps a gradient monotonic.
            Format::Gray8 => self.samples.extend(row.iter().step_by(step).copied()),
            Format::Gray16 => self.samples.extend(row.iter().step_by(step * 2).copied()),
            Format::Rgb8 => {
                for px in row.chunks(3).step_by(step) {
                    self.samples.extend_from_slice(px);
                }
            }
            Format::Rgb16 => {
                for px in row.chunks(6).step_by(step) {
                    self.samples.extend_from_slice(&[px[0], px[2], px[4]]);
                }
            }
        }
        self.kept += 1;
        self.geom.height = Some(self.kept);
    }

    /// Every other row and every other pixel of what was kept, and a doubled step from
    /// here: the result is the same nearest neighbour sample of the whole page, one
    /// notch coarser, in a quarter of the room.
    fn halve(&mut self) {
        let (wide, channels) = (self.geom.stride, self.geom.format.channels());
        let kept = std::mem::take(&mut self.samples);
        let mut coarser = Vec::with_capacity(kept.len() / 4 + 1);
        for row in kept.chunks(wide).step_by(2) {
            for px in row.chunks(channels).step_by(2) {
                coarser.extend_from_slice(px);
            }
        }
        self.samples = coarser;
        self.step = self.step.saturating_mul(2).max(1);
        let wide = self.geom.width.div_ceil(2).max(1);
        self.geom.width = wide;
        self.geom.stride = self.geom.format.row_bytes(wide);
        self.kept = self.kept.div_ceil(2);
        self.geom.height = Some(self.kept);
    }
}

impl<R: Read> Raster<R> {
    pub fn new(src: R, geom: Geometry) -> Raster<R> {
        Raster {
            src,
            wire: geom,
            geom,
            ahead: 0,
            aside: 0,
            cap: u32::MAX,
            rows: 0,
            pulled: 0,
            spent: false,
            pipe: None,
            failed: false,
            tee: None,
            press: None,
            raw: None,
        }
    }

    /// Hand out only the window of the page between (`left`, `top`) and
    /// (`left` + `width`, `top` + `height`), in samples and rows of the source.
    ///
    /// This exists because a flatbed can take the offset and still draw the picture from
    /// the corner of the glass — which is what epsonscan2 does with `tl-x`/`tl-y` — and a
    /// client that asked for 80 × 40 mm at 10 / 5 mm wants the 80 × 40 that is in the
    /// 90 × 45 it got, not the extra glass on two edges. The rows above the window are read
    /// and thrown away rather than skipped, because the backend has to be drained to the end
    /// of the frame either way; the columns go the same row at a time, so nobody holds a
    /// page.
    ///
    /// Nothing checks that the window is inside the page: the caller has the frame the
    /// device announced and is the one that knows what it asked for. A window that runs off
    /// the edge yields the rows and columns that exist.
    pub fn crop(mut self, left: u32, top: u32, width: u32, height: u32) -> Raster<R> {
        if width == 0 || height == 0 {
            return self;
        }
        self.aside = left;
        self.ahead = top;
        self.cap = height;
        self.geom = Geometry {
            width,
            height: Some(height),
            format: self.wire.format,
            stride: self.wire.format.row_bytes(width),
        };
        self
    }

    /// Run the page through the filters a client named, over the rows as they come.
    ///
    /// Inside the crop and outside the tee, on purpose: the window is the page the person
    /// asked for, and the picture on the Files row has to be the one that was filed rather
    /// than the one that was not. A page that named nothing, or a lineart page that has no
    /// tone scale to work on, gets no pipe at all and reads exactly as it did.
    pub fn with_filters(mut self, asked: &[Filter]) -> Raster<R> {
        self.pipe = Pipe::new(asked, self.geom);
        self
    }

    /// Also keep a copy of the page no wider and no taller than `max`, for a caller
    /// that has to show the scan without holding it. Read it back with [`Raster::thumbnail`]
    /// once the page is done.
    pub fn with_thumb(mut self, max: u32) -> Raster<R> {
        self.tee = Some(Tee::of(self.geom, max));
        self
    }

    /// Also keep a second copy, aimed at `max`, beside the one [`Raster::with_thumb`]
    /// makes.
    ///
    /// A batch dialog is the reason this is not the same picture: it draws the page at the
    /// width of its card, so the 256 px that suits a Files row is scaled *up* there and comes
    /// out soft. Sampling the second copy off the same rows is the only way to have both —
    /// there is no decoder here, so once the rows have gone past there is nothing left to
    /// make a picture from.
    pub fn with_press(mut self, max: u32) -> Raster<R> {
        self.press = Some(Tee::of(self.geom, max));
        self
    }

    /// Also keep the whole page as it arrived, every row and every sample, ahead of any
    /// filter. Read it back with [`Raster::raw`] when the page is done.
    ///
    /// The tees cannot stand in for it: they sample, and they are fed the rows the pipe
    /// gave back rather than the ones the wire gave. This is for a caller that has to be
    /// able to run a *different* filter list over the same pixels later, which nothing here
    /// can do once the rows have gone — there is no decoder, so a page that was not held
    /// while it was here cannot be re-filtered afterwards.
    pub fn with_raw(mut self) -> Raster<R> {
        self.raw = Some(Vec::new());
        self
    }

    /// The page as it arrived, and the geometry that says so — `height` counted rather than
    /// believed, since a frame that will not say is a normal thing. `None` is a caller that
    /// asked for no copy.
    pub fn raw(&self) -> Option<(Geometry, Vec<u8>)> {
        let samples = self.raw.as_ref()?;
        (!samples.is_empty()).then(|| {
            let mut geom = self.geom;
            // Counted off the bytes rather than the row counter: a caller that stopped the
            // page early handed out fewer rows than it pulled, and a filter holds a row or
            // two at the end of every page.
            geom.height = Some(
                u32::try_from(samples.len() / geom.row_bytes().max(1)).unwrap_or(u32::MAX),
            );
            (geom, samples.clone())
        })
    }

    /// The sampled page and the geometry that describes it, or `None` when nothing was
    /// kept. The samples are eight-bit whether the page was or not, and owned: a caller
    /// that hands them to an encoder on another thread cannot borrow them from here.
    pub fn thumbnail(&self) -> Option<(Geometry, Vec<u8>)> {
        Self::kept(self.tee.as_ref())
    }

    /// The batch dialog's copy, at the size [`Raster::with_press`] was given — the same
    /// rows through the same needle, aimed wider.
    pub fn press_picture(&self) -> Option<(Geometry, Vec<u8>)> {
        Self::kept(self.press.as_ref())
    }

    /// A tee that saw at least one row, as the geometry and the samples that describe it.
    fn kept(tee: Option<&Tee>) -> Option<(Geometry, Vec<u8>)> {
        let tee = tee?;
        (tee.kept > 0).then(|| (tee.geom, tee.samples.clone()))
    }

    pub fn geometry(&self) -> Geometry {
        self.geom
    }

    /// Rows read so far. Equals the height once the page is finished.
    pub fn rows(&self) -> u32 {
        self.rows
    }

    /// The next row of samples, resized to the geometry's own width, or `false`
    /// when the page ended cleanly.
    pub fn next_row(&mut self, row: &mut Vec<u8>) -> io::Result<bool> {
        if self.failed {
            return Err(truncated());
        }
        row.clear();
        if self.geom.width == 0 {
            return Ok(false);
        }
        // A cropped page ends at its own height, not at the frame's: the rows past it are
        // still on the wire and belong to whoever drains it.
        if self.rows >= self.cap {
            return Ok(false);
        }
        if self.pipe.is_some() {
            return self.piped(row);
        }
        while self.ahead > 0 {
            self.ahead -= 1;
            if !self.pull(row)? {
                return Ok(false);
            }
        }
        if !self.pull(row)? {
            return Ok(false);
        }
        self.window(row);
        self.sample(row);
        self.rows += 1;
        Ok(true)
    }

    /// The same page through the filters it was asked for.
    ///
    /// A row a filter is holding is a row this call cannot answer with yet — the head of a
    /// page a curve is measured from, the row below the one a blur is finishing — so it
    /// reads on. What stops the reading is the page's own row count rather than the frame's:
    /// the rows under a crop belong to whoever drains it, and a filter has no claim on them.
    fn piped(&mut self, row: &mut Vec<u8>) -> io::Result<bool> {
        let Self {
            src,
            geom,
            wire,
            aside,
            ahead,
            cap,
            pulled,
            spent,
            failed,
            pipe,
            rows,
            tee,
            press,
            raw: whole,
        } = self;
        let pipe = pipe.as_mut().expect("a filtered page has a pipe");
        loop {
            if let Some(done) = pipe.pop() {
                *row = done;
                for tee in tee.iter_mut().chain(press.iter_mut()) {
                    tee.accept(*rows, row, *geom);
                }
                *rows += 1;
                return Ok(true);
            }
            if *spent || *pulled >= *cap {
                if pipe.ended() {
                    return Ok(false);
                }
                pipe.finish();
                continue;
            }
            while *ahead > 0 {
                *ahead -= 1;
                // The rows above the window are read into the caller's buffer and dropped:
                // they never enter the pipe, so nothing else has anywhere to put them.
                if !pull(src, *wire, row, failed)? {
                    *spent = true;
                    break;
                }
            }
            if *spent || *pulled >= *cap {
                continue;
            }
            let mut raw = Vec::with_capacity(wire.stride);
            if !pull(src, *wire, &mut raw, failed)? {
                *spent = true;
                continue;
            }
            *pulled += 1;
            if *aside > 0 || geom.width < wire.width {
                raw = shifted(&raw, wire.format, *aside, geom.width);
            }
            // The copy is of the row as it arrived, which is the whole point of it: the pipe
            // is about to change what the page looks like, and a caller that keeps this wants
            // to choose that change itself, later.
            if let Some(whole) = whole {
                whole.extend_from_slice(&raw);
            }
            pipe.push(raw);
        }
    }

    /// One row off the wire, padding cut. `false` is the end of the page, and a piece of a
    /// row is not: that is a device that went away during the scan, which is the case this
    /// whole design exists to survive — it has to be an error rather than a thin image
    /// nobody notices.
    fn pull(&mut self, row: &mut Vec<u8>) -> io::Result<bool> {
        pull(&mut self.src, self.wire, row, &mut self.failed)
    }

    /// The samples at the head of a row that belong to the glass rather than the page.
    fn window(&mut self, row: &mut Vec<u8>) {
        if self.aside > 0 || self.geom.width < self.wire.width {
            *row = shifted(row, self.wire.format, self.aside, self.geom.width);
        }
    }

    /// Feed a row to any copy the page carries, at the row number it is on.
    fn sample(&mut self, row: &[u8]) {
        for tee in self.tee.iter_mut().chain(self.press.iter_mut()) {
            tee.accept(self.rows, row, self.geom);
        }
        if let Some(raw) = self.raw.as_mut() {
            raw.extend_from_slice(row);
        }
    }

    /// Where the page ended, for the caller that has to decide between an empty
    /// scan and a broken one.
    pub fn into_inner(self) -> R {
        self.src
    }

    /// The whole page in one buffer, and how many rows that turned out to be.
    ///
    /// For a format that has to state the height before it writes a byte, which
    /// means holding the page: an A4 colour scan at 300 dpi is 26 MB on a box that
    /// has 1 GB of it. A backend that reports `lines` avoids this, and so should a
    /// caller that can.
    pub fn read_page(&mut self) -> io::Result<(Vec<u8>, u32)> {
        let row_bytes = self.geom.row_bytes();
        let mut page = Vec::new();
        let mut row = Vec::new();
        while self.next_row(&mut row)? {
            page.extend_from_slice(&row);
        }
        let rows = page.len().checked_div(row_bytes).unwrap_or(0);
        Ok((page, u32::try_from(rows).unwrap_or(u32::MAX)))
    }
}

/// One row off the wire, in the shape [`Raster::pull`] wants it: read whole, or the page is
/// over. The free function is what lets a filtered page read a row while it holds the pipe.
fn pull<R: Read>(
    src: &mut R,
    wire: Geometry,
    row: &mut Vec<u8>,
    failed: &mut bool,
) -> io::Result<bool> {
    row.clear();
    // A padded stride is read whole and then cut: the padding belongs to the backend's
    // buffer, not to the picture.
    read_exact_or_eof(src, row, wire.stride)?;
    if row.len() == wire.stride {
        row.truncate(wire.row_bytes());
        return Ok(true);
    }
    if !row.is_empty() {
        *failed = true;
        return Err(truncated());
    }
    Ok(false)
}

/// The window inside a row that arrived at the source's own width.
///
/// Byte-aligned for every format but the lineart one, where a sample is a bit and the
/// window rarely starts on a byte boundary; there the row is re-packed one bit at a time,
/// which is the same arithmetic the encoders already do to read it.
fn shifted(row: &[u8], format: Format, left: u32, width: u32) -> Vec<u8> {
    let left = usize::try_from(left).unwrap_or(usize::MAX);
    let wide = usize::try_from(width).unwrap_or(usize::MAX);
    if format == Format::Mono1 {
        let mut out = vec![0u8; wide.div_ceil(8)];
        for x in 0..wide {
            let from = left + x;
            if row
                .get(from / 8)
                .is_some_and(|b| b & (128 >> (from % 8)) != 0)
            {
                out[x / 8] |= 128 >> (x % 8);
            }
        }
        return out;
    }
    let per = format.row_bytes(1);
    let from = left.saturating_mul(per).min(row.len());
    let to = (left + wide).saturating_mul(per).min(row.len());
    row[from..to].to_vec()
}

/// A page with nothing in it, which is not an image of anything.
pub(crate) fn no_data() -> io::Error {    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "the scan produced no image data",
    )
}

fn truncated() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "the scan data ended in the middle of a row",
    )
}

/// Fill `buf` with `want` appended bytes, stopping short only at a real EOF.
fn read_exact_or_eof<R: Read>(src: &mut R, buf: &mut Vec<u8>, want: usize) -> io::Result<()> {
    let start = buf.len();
    buf.resize(start + want, 0);
    let mut got = 0;
    while got < want {
        match src.read(&mut buf[start + got..start + want]) {
            Ok(0) => break,
            Ok(read) => got += read,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                buf.truncate(start + got);
                return Err(e);
            }
        }
    }
    buf.truncate(start + got);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(bytes: &[u8], geom: Geometry) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut r = Raster::new(bytes, geom);
        let mut row = Vec::new();
        while r.next_row(&mut row).unwrap() {
            out.push(row.clone());
        }
        assert_eq!(r.rows() as usize, out.len());
        out
    }

    fn geom(width: u32, height: i32, format: Format, stride: i32) -> Geometry {
        Geometry::new(width, height, format, stride)
    }

    #[test]
    fn a_row_is_the_width_it_claims_and_no_padding() {
        // The L3210 at 1700 px colour: 5100 bytes, no padding.
        let g = geom(2, 1, Format::Rgb8, 6);
        let got = rows(&[1, 2, 3, 4, 5, 6], g);
        assert_eq!(got, vec![vec![1, 2, 3, 4, 5, 6]]);
    }

    #[test]
    fn a_padded_stride_is_cut_to_the_picture() {
        let g = geom(2, 1, Format::Gray8, 4);
        let got = rows(&[9, 10, 0, 0], g);
        assert_eq!(got, vec![vec![9u8, 10]]);
    }

    #[test]
    fn a_stride_smaller_than_the_row_is_widened_to_fit() {
        // A backend that reports a byte count it cannot mean must not be able to
        // ask for an endless row of nothing.
        let g = geom(4, 1, Format::Rgb8, 3);
        assert_eq!(g.stride, 12);
        let got = rows(&[7; 12], g);
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn lineart_is_eight_pixels_to_the_byte() {
        // 1700 px needs 213 bytes, which is what the device reports as one line.
        assert_eq!(Format::Mono1.row_bytes(1700), 213);
        assert_eq!(Format::Mono1.row_bytes(8), 1);
        assert_eq!(Format::Mono1.row_bytes(9), 2);
        let g = geom(12, 1, Format::Mono1, 2);
        let got = rows(&[0b1010_1010, 0b1111_0000], g);
        assert_eq!(got, vec![vec![0xAA, 0xF0]]);
    }

    #[test]
    fn several_rows_come_out_in_order() {
        let g = geom(3, 2, Format::Gray8, 3);
        let got = rows(&[1, 2, 3, 4, 5, 6], g);
        assert_eq!(got, vec![vec![1, 2, 3], vec![4, 5, 6]]);
    }

    #[test]
    fn a_page_that_stops_mid_row_is_an_error_not_a_short_image() {
        let g = geom(4, 2, Format::Gray8, 4);
        let mut r = Raster::new(&[1, 2, 3, 4, 5, 6][..], g);
        let mut row = Vec::new();
        assert!(r.next_row(&mut row).unwrap());
        let e = r.next_row(&mut row).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof, "{e}");
        // Asking again cannot turn the failure into an endless wait.
        assert!(r.next_row(&mut row).is_err());
    }

    #[test]
    fn data_that_ends_on_a_row_boundary_is_a_finished_page() {
        let g = geom(2, -1, Format::Gray8, 2);
        let got = rows(&[1, 2, 3, 4], g);
        assert_eq!(got, vec![vec![1, 2], vec![3, 4]]);
    }

    #[test]
    fn no_data_at_all_is_an_empty_page() {
        let g = geom(4, -1, Format::Gray8, 4);
        assert!(rows(b"", g).is_empty());
    }

    #[test]
    fn an_unknown_height_is_discovered_by_counting() {
        let g = geom(2, 0, Format::Gray8, 2);
        assert_eq!(g.height, None, "0 and negative both mean unsaid");
        let mut r = Raster::new(&[1, 2, 3, 4, 5, 6][..], g);
        let mut row = Vec::new();
        while r.next_row(&mut row).unwrap() {}
        assert_eq!(r.rows(), 3);
    }

    #[test]
    fn the_whole_page_comes_back_with_its_row_count() {
        let mut r = Raster::new(&[1, 2, 3, 4, 5, 6][..], geom(2, -1, Format::Gray8, 2));
        let (page, rows) = r.read_page().unwrap();
        assert_eq!(page, vec![1, 2, 3, 4, 5, 6]);
        assert_eq!(rows, 3);
        // A padded stride is gone from the page too, not just from the rows.
        let mut padded = Raster::new(&[1, 2, 0, 3, 4, 0][..], geom(2, -1, Format::Gray8, 3));
        assert_eq!(padded.read_page().unwrap(), (vec![1u8, 2, 3, 4], 2));
    }

    #[test]
    fn sixteen_bit_rows_are_twice_the_pixels() {
        let g = geom(2, 1, Format::Rgb16, 12);
        assert_eq!(g.row_bytes(), 12);
        assert_eq!(Format::Rgb16.bits_per_sample(), 16);
        assert_eq!(Format::Rgb16.channels(), 3);
        assert_eq!(Format::Gray16.channels(), 1);
    }

    #[test]
    fn a_piped_page_is_kept_whole_and_as_it_arrived() {
        // One bright pixel in a dark 4 x 5 page. The blur smears it into its neighbours, so
        // the rows handed out are not the rows that arrived — and a caller that wants to
        // choose a different filter later has to be given the ones that did.
        let mut page = vec![0u8; 20];
        page[2 * 4 + 2] = 255;
        let mut raster = Raster::new(io::Cursor::new(page.clone()), geom(4, 5, Format::Gray8, 4))
            .with_filters(&[Filter::Blur])
            .with_raw();
        let mut row = Vec::new();
        let mut out = Vec::new();
        while raster.next_row(&mut row).unwrap() {
            out.extend_from_slice(&row);
        }
        assert_ne!(out, page, "the blur reached the rows the caller sees");
        let (geom, kept) = raster.raw().expect("the pipe let every row past");
        assert_eq!(
            (geom.width, geom.height, geom.format),
            (4, Some(5), Format::Gray8),
            "an unknown height is counted off the bytes, not believed"
        );
        assert_eq!(kept, page, "and none of them altered");
    }

    #[test]
    fn a_page_that_kept_nothing_says_so() {
        let mut r = Raster::new(&[1, 2, 3, 4][..], geom(2, 2, Format::Gray8, 2));
        assert!(r.raw().is_none(), "no with_raw, no copy");
        r = r.with_raw();
        let mut row = Vec::new();
        while r.next_row(&mut row).unwrap() {}
        assert_eq!(r.raw().map(|(_, kept)| kept), Some(vec![1u8, 2, 3, 4]));
    }

    /// Rows read, thumbnail out.
    fn thumb(bytes: &[u8], g: Geometry, max: u32) -> Option<(Geometry, Vec<u8>)> {
        let mut r = Raster::new(bytes, g).with_thumb(max);
        let mut row = Vec::new();
        while r.next_row(&mut row).unwrap() {}
        r.thumbnail()
    }

    #[test]
    fn a_thumbnail_keeps_every_step_th_row_and_pixel() {
        // 8x4 at a 4 px budget: the step is two on both axes, so the kept samples are
        // row 0 and row 2 of the original, columns 0, 2, 4 and 6 of each.
        let page: Vec<u8> = (0..4u8).flat_map(|y| (0..8u8).map(move |x| y * 10 + x)).collect();
        let (g, samples) = thumb(&page, geom(8, 4, Format::Gray8, 8), 4).unwrap();
        assert_eq!((g.width, g.format), (4, Format::Gray8));
        assert_eq!(g.height, Some(2), "rows 0 and 2 of {}", 4);
        assert_eq!(samples, vec![0, 2, 4, 6, 20, 22, 24, 26]);
    }

    #[test]
    fn a_page_whose_height_was_never_said_makes_the_sample_coarser_instead_of_bigger() {
        // 4 px wide, height unsaid, budget of 2: the step starts at two and four rows are
        // allowed before the sample halves itself, so the fourth accepted row arrives in a
        // thumbnail that is one pixel across and holds rows 0, 4 and 8.
        let page: Vec<u8> = (0..12u8).flat_map(|y| [y * 10; 4]).collect();
        let (g, samples) = thumb(&page, geom(4, -1, Format::Gray8, 4), 2).unwrap();
        assert_eq!((g.width, g.height), (1, Some(3)), "{samples:?}");
        assert_eq!(samples, vec![0, 40, 80]);
    }

    #[test]
    fn every_format_becomes_eight_bit_samples_of_the_same_page() {
        // Lineart: a set bit is ink, so the kept pixels are black and white bytes rather
        // than bits, and the same ones `jpeg::samples` would have drawn.
        let (g, mono) = thumb(
            &[0b1111_0000, 0, 0, 0],
            geom(12, 2, Format::Mono1, 2),
            6,
        )
        .unwrap();
        assert_eq!((g.width, g.format), (6, Format::Gray8));
        assert_eq!(g.height, Some(1), "one row of two, the same step");
        assert_eq!(
            mono,
            vec![0, 0, 255, 255, 255, 255],
            "ink over the left half of the first byte: pixels 0 and 2 are black"
        );

        // Colour, 16-bit: the high byte of each sample, which is what the encoder takes
        // for the same reason — a gradient stays monotonic.
        let row: Vec<u8> = (1..=4u8)
            .flat_map(|p| [p, 0, p * 2, 0, p * 3, 0])
            .collect();
        let (g, rgb) = thumb(&row, geom(4, 1, Format::Rgb16, 24), 2).unwrap();
        assert_eq!((g.width, g.format), (2, Format::Rgb8));
        assert_eq!(rgb, vec![1, 2, 3, 3, 6, 9], "pixels 0 and 2, high bytes");
    }

    #[test]
    fn a_thumbnail_that_saw_no_rows_is_no_thumbnail() {
        assert!(thumb(b"", geom(4, -1, Format::Gray8, 4), 8).is_none());
    }

    /// The batch dialog's case: one pass of the rows has to leave two sizes behind — the
    /// Files row's and the card's — and neither may borrow the other's needle.
    #[test]
    fn the_two_samples_of_one_page_are_two_sizes_of_the_same_pixels() {
        let page: Vec<u8> = (0..256u16).map(|i| i as u8).collect();
        let mut r = Raster::new(&page[..], geom(16, 16, Format::Gray8, 16))
            .with_thumb(4)
            .with_press(8);
        let mut row = Vec::new();
        while r.next_row(&mut row).unwrap() {}
        let (narrow, small) = r.thumbnail().expect("the row's picture");
        let (wide, shown) = r.press_picture().expect("the dialog's");
        assert_eq!((narrow.width, narrow.height), (4, Some(4)));
        assert_eq!((wide.width, wide.height), (8, Some(8)));
        // Every pixel the coarse sample kept is the same pixel of the fine one, two along
        // in both directions: two budgets, one page, no second pass over the rows.
        for y in 0..4u32 {
            for x in 0..4u32 {
                assert_eq!(
                    small[(y * 4 + x) as usize],
                    shown[(y * 2 * 8 + x * 2) as usize],
                    "pixel {y},{x} of the small one"
                );
            }
        }
    }

    /// Rows read through a window, so the crop's tests say the page once.
    fn cut(bytes: &[u8], g: Geometry, at: (u32, u32, u32, u32)) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut r = Raster::new(bytes, g).crop(at.0, at.1, at.2, at.3);
        assert_eq!(r.geometry().width, at.2, "the window is the page now");
        assert_eq!(r.geometry().height, Some(at.3));
        let mut row = Vec::new();
        while r.next_row(&mut row).unwrap() {
            out.push(row.clone());
        }
        out
    }

    /// The case the crop exists for: the box a flatbed drew from the corner of its glass.
    #[test]
    fn a_window_is_the_box_inside_the_page() {
        // Pixels 0..=15 in four rows of four, so row 1 is 4 5 6 7.
        let page: Vec<u8> = (0..16).collect();
        let got = cut(&page, geom(4, 4, Format::Gray8, 4), (1, 1, 2, 2));
        assert_eq!(got, vec![vec![5u8, 6], vec![9, 10]]);
    }

    #[test]
    fn lineart_is_cut_at_the_bit_and_not_at_the_byte() {
        // Sixteen pixels, ink at 4..=8. Two across from pixel 2 is pixels 2..=9.
        let page = [0b0000_1111u8, 0b1000_0000];
        let got = cut(&page, geom(16, 1, Format::Mono1, 2), (2, 0, 8, 1));
        assert_eq!(got, vec![vec![0b0011_1110u8]], "re-packed, not shifted whole bytes");
        // A whole byte off the front is the same answer, which is the case a 10 mm margin at
        // 300 dpi is (118 px, and 118 is not a multiple of eight).
        assert_eq!(
            cut(&page, geom(16, 1, Format::Mono1, 2), (8, 0, 8, 1)),
            vec![vec![0b1000_0000u8]]
        );
    }

    #[test]
    fn a_window_never_splits_a_sixteen_bit_sample() {
        let page: Vec<u8> = (1..=8).collect();
        let got = cut(&page, geom(4, 1, Format::Gray16, 8), (1, 0, 2, 1));
        assert_eq!(got, vec![vec![3u8, 4, 5, 6]], "pixels 1 and 2, both halves");

        let rgb: Vec<u8> = (1..=36).collect();
        assert_eq!(
            cut(&rgb, geom(3, 2, Format::Rgb16, 18), (1, 1, 2, 1))[0],
            vec![25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36],
            "the second row, pixels 1 and 2"
        );
    }

    /// A padded stride belongs to the wire, and the window has to be cut out of the
    /// picture rather than out of the padding.
    #[test]
    fn a_padded_row_is_cut_after_the_padding_is_gone() {
        let page = [1, 2, 3, 0, 4, 5, 6, 0];
        assert_eq!(
            cut(&page, geom(3, 2, Format::Gray8, 4), (1, 0, 2, 2)),
            vec![vec![2u8, 3], vec![5, 6]]
        );
    }

    #[test]
    fn a_cropped_page_ends_at_its_own_height_and_leaves_the_rest_on_the_wire() {
        let page: Vec<u8> = (0..20).collect();
        let mut r = Raster::new(&page[..], geom(2, 10, Format::Gray8, 2)).crop(0, 3, 2, 4);
        let mut row = Vec::new();
        let mut got = Vec::new();
        while r.next_row(&mut row).unwrap() {
            got.push(row.clone());
        }
        assert_eq!(got, vec![vec![6u8, 7], vec![8, 9], vec![10, 11], vec![12, 13]]);
        // Seven of the ten rows were read, four handed out: a page that stops short of the
        // rows the device announced stops because of its own height, not because it ran out.
        let mut left = Vec::new();
        r.into_inner().read_to_end(&mut left).unwrap();
        assert_eq!(left.len(), 6);
    }

    #[test]
    fn a_window_shorter_than_the_data_it_was_given_is_the_rows_that_exist() {
        assert_eq!(
            cut(&[1, 2, 3, 4], geom(2, 2, Format::Gray8, 2), (0, 0, 2, 9)),
            vec![vec![1u8, 2], vec![3, 4]]
        );
    }

    #[test]
    fn an_uncropped_page_is_still_measured_by_the_data_rather_than_its_announcement() {
        // Not a crop's business: a backend that announced two rows and sent five still gives
        // five, because the frame is what the device says it drew.
        let page: Vec<u8> = (0..10).collect();
        assert_eq!(rows(&page, geom(2, 2, Format::Gray8, 2)).len(), 5);
    }

    /// The thumbnail is a picture of the page the client gets, so the window has to be
    /// inside the row before the sample is taken from it.
    #[test]
    fn a_sampled_crop_is_a_thumbnail_of_the_window() {
        let page: Vec<u8> = (0..16).collect();
        let mut r = Raster::new(&page[..], geom(4, 4, Format::Gray8, 4))
            .crop(1, 1, 2, 2)
            .with_thumb(8);
        let mut row = Vec::new();
        while r.next_row(&mut row).unwrap() {}
        let (g, samples) = r.thumbnail().expect("two rows were sampled");
        assert_eq!((g.width, g.height), (2, Some(2)));
        assert_eq!(samples, vec![5u8, 6, 9, 10]);
    }
}
