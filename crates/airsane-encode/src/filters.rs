//! The filters a scan page can name, run over the rows while they go past.
//!
//! The other implementation runs its filters by shelling out to ImageMagick (`api.js:138`,
//! `config.js:133-165`), which asks the box to have a program installed before a button
//! works and pushes a page through a pipe twice. Here they are part of the same pass over
//! the rows that the encoder is already making: the cost is one table lookup per sample,
//! and there is nothing to be missing.
//!
//! Five are published, and they are the five that a row of samples is enough to run:
//! `auto-level`, `auto-contrast`, `more-contrast`, `threshold`, `blur`. The two of theirs that
//! are not here — `descreen` and `dewarp` — are not published either: the page they need is
//! 26 MB at 300 dpi and 400 MB at 1200, on a box that has 931 MB of memory to spend in total.
//!
//! Two of the five want a statistic of the whole page, and the rows cannot wait for it: a
//! JPEG states its height and leaves as the rows come, so the last sample is counted after
//! the first one was written. What one pass can do is measure the head of the page and
//! apply that curve to all of it, which is what [`Pipe`] does — see [`HEAD`].

use crate::raster::{Format, Geometry};
use std::collections::VecDeque;

/// How much of a page is held while a curve is measured from it, in bytes of samples.
///
/// A few hundred rows of A4 at 300 dpi. A budget rather than a share of the page, because
/// a page has no known size: a feeder that will not stop, and a backend that answers
/// `lines = -1`, both outrun anything named as a fraction of them.
const HEAD: usize = 4 << 20;

/// Where [`Filter::Threshold`] cuts, as a share of whatever tone scale reaches it: upstream's
/// `-channel RGB -threshold 80%` (`/usr/lib/scanservjs/server/classes/config.js:86-87`) is 80 %
/// of `QuantumRange` = 52428, and an eight-bit sample gets there as `v * 257`, so 204 is the last
/// value that stays ink. Measured on swatches: `srgb(204,204,204)` → black, `srgb(210,210,210)`
/// → white.
///
/// Not half, which is what it was ported at and is why the box came back white. A preview of a
/// printed page at 100 dpi has its paper at 245 and its strokes at 140–200, because the lamp
/// averages a thin stroke into the pixels around it: cut at 128 that page has 0.03 % black left,
/// at 204 it has 4.8 %, which is the text. The cut is deliberately closer to the light end — a
/// stroke that is uncertain becomes ink rather than paper, which is what you want out of a
/// binarization whose only job is to be readable.
const BINARY_CUT: u8 = 205;

/// How much of the page [`Filter::MoreContrast`] pinches off each end before the rest is spread
/// out to full black and white: twenty thousandths, which is ImageMagick's
/// `-contrast-stretch 2%x2%`.
///
/// Chosen off twelve renders of the same kept page rather than from the upstream command, whose
/// `+contrast +contrast +contrast` measures *narrower* than the page it is given (ink/paper gap
/// 83.9 → 78.1). Two percent is the setting that reads solid on a sheet of printed Chinese: the
/// strokes go to 78 where they were at 159, and the price is that the paper's uneven lighting
/// comes out with them.
const STRETCH_CLIP: u64 = 20;

/// A filter the scan page can put in its dropdown, under the name its `filter.*` keys
/// already translate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// The darkest and lightest tones of the page spread out to black and white.
    AutoLevel,
    /// The same, with half a percent of the page pinched off each end.
    AutoContrast,
    /// The page's own tone scale, two percent of it pinched off each end, spread out to full
    /// black and white — the same stretch as [`Filter::AutoContrast`] and
    /// [`Filter::AutoLevel`], pinched harder. Not an S-curve: a curve pivoted on the middle of
    /// the scale lightens the strokes of a sheet that lives at 150–255 instead of darkening them.
    MoreContrast,
    /// Four fifths of the tone scale, and nothing between — decided per channel, which is what
    /// the upstream command says and what keeps a blue heading blue: the ink of a colour page is
    /// made of one channel, so cutting the others against the same value is how it stays visible.
    Threshold,
    /// The `[1 2 1; 2 4 2; 1 2 1]` average of a sample and its eight neighbours, which is
    /// what softens a JPEG's blocks and a photocopied halftone.
    Blur,
}

impl Filter {
    /// The filters this build has, in the order they run. `/api/v1/context` publishes these
    /// names and no others, which is what keeps a dropdown entry from being a promise nobody
    /// in the daemon keeps.
    pub const ALL: [Filter; 5] = [
        Filter::AutoLevel,
        Filter::AutoContrast,
        Filter::MoreContrast,
        Filter::Threshold,
        Filter::Blur,
    ];

    /// The name a request uses, and the one this crate answers to.
    pub fn name(self) -> &'static str {
        match self {
            Filter::AutoLevel => "auto-level",
            Filter::AutoContrast => "auto-contrast",
            Filter::MoreContrast => "more-contrast",
            Filter::Threshold => "threshold",
            Filter::Blur => "blur",
        }
    }
}

/// Sort the names a client asked for into the ones that run and the ones nobody has.
///
/// The order the request gave them is not kept: two filters that rescale the tone curve
/// compose one way and not the other, and a person who ticks two boxes in the opposite
/// order should get the same page. Names that are not filters come back so the route can
/// say so out loud rather than hand over an unfiltered scan quietly.
pub fn resolve(names: &[&str]) -> (Vec<Filter>, Vec<String>) {
    let mut asked = Vec::new();
    let mut unknown = Vec::new();
    for name in names {
        match Filter::ALL.iter().find(|f| f.name().eq_ignore_ascii_case(name)) {
            Some(f) if !asked.contains(f) => asked.push(*f),
            Some(_) => {}
            None => unknown.push((*name).to_string()),
        }
    }
    asked.sort_by_key(|f| Filter::ALL.iter().position(|a| a == f).unwrap_or(usize::MAX));
    (asked, unknown)
}

/// The rows of one page, in and out.
///
/// A row goes in at [`Pipe::push`] and a row comes out at [`Pipe::pop`], and they are not
/// necessarily the same row: the head of the page is held while a curve is measured from it,
/// and a blur finishes a row by looking at the one below it. [`Pipe::finish`] says there are
/// no more rows in, and whatever is held comes out then.
#[derive(Debug)]
pub(crate) struct Pipe {
    /// Bytes in one sample: one for an eight-bit page, two for a sixteen-bit one, which is
    /// the difference between a table lookup and a table lookup with a leftover byte.
    sample: usize,
    /// Samples in one pixel.
    channels: usize,
    /// The head while it is still being counted. `None` is a page whose curve was either
    /// known before its first row or is not wanted at all.
    head: Option<Head>,
    /// One table per channel, indexed by the high byte of a sample.
    tables: Option<Vec<[u8; 256]>>,
    level: bool,
    contrast: bool,
    curve: bool,
    binary: bool,
    blur: bool,
    /// Rows in, none out yet: the head, waiting for its own table.
    wait: Vec<Vec<u8>>,
    /// The last two rows a blur is working across, oldest first, already levelled and
    /// blurred along their own length.
    win: VecDeque<Vec<u8>>,
    /// Rows the encoder can have, in the order they arrived.
    out: VecDeque<Vec<u8>>,
    /// Every row of the page has been given, so the window has been flushed.
    end: bool,
}

/// What the head of a page looks like, in counts rather than pixels.
#[derive(Debug)]
struct Head {
    /// Samples per bin, per channel. 256 bins whatever the depth, because a curve is drawn
    /// over eight bits either way.
    bins: Vec<[u32; 256]>,
    /// Bytes of samples held, against [`HEAD`].
    bytes: usize,
}

impl Pipe {
    /// The pipe a page needs, or `None` when it needs none: no filter named, or a lineart
    /// page that is already black and white and has no tone scale to work on.
    pub(crate) fn new(asked: &[Filter], geom: Geometry) -> Option<Pipe> {
        if asked.is_empty() {
            // Nothing to run, so nothing to hold: the page keeps the path it had before
            // there were filters, one row at a time and no queue in between.
            return None;
        }
        let sample = match geom.format {
            Format::Mono1 => return None,
            Format::Gray8 | Format::Rgb8 => 1,
            Format::Gray16 | Format::Rgb16 => 2,
        };
        let has = |f: Filter| asked.contains(&f);
        let mut pipe = Pipe {
            sample,
            channels: geom.format.channels(),
            head: None,
            tables: None,
            level: has(Filter::AutoLevel),
            contrast: has(Filter::AutoContrast),
            // Upstream puts more-contrast *after* the cut (`config.js:76-96`, joined in that order
            // by `filter-builder.js`), so on his chain `+contrast ×3` moves nothing once the page is
            // bilevel — measured identical. Our stretch runs before the cut and does move it: on the
            // owner's Chinese page, ink 5.97 % cut-only against 9.94 % stretched first, at the same
            // hue share. 0.2.4 gated this off to match his degeneracy and the page got worse — the
            // strokes thinned out, which is the 「发虚」 the whole thread started on. His order is
            // how he builds a command, not the acceptance test; the density stands.
            curve: has(Filter::MoreContrast),
            binary: has(Filter::Threshold),
            blur: has(Filter::Blur),
            wait: Vec::new(),
            win: VecDeque::new(),
            out: VecDeque::new(),
            end: false,
        };
        if pipe.level || pipe.contrast || pipe.curve {
            // All three are a count of the page's own tones, which is why they hold the head for
            // the same reason. A cut needs no count at all: it is one number against one pixel.
            pipe.head = Some(Head {
                bins: vec![[0u32; 256]; pipe.channels],
                bytes: 0,
            });
        }
        Some(pipe)
    }

    /// A row of the page, already cut to the window the page is being handed out in.
    pub(crate) fn push(&mut self, row: Vec<u8>) {
        if let Some(head) = self.head.as_mut() {
            head.add(&row, self.sample, self.channels);
            head.bytes += row.len();
            self.wait.push(row);
            if head.bytes >= HEAD {
                self.measure();
                self.release();
            }
            return;
        }
        let mut row = row;
        self.point(&mut row);
        self.forward(row);
    }

    /// A finished row, when the pipe has one.
    pub(crate) fn pop(&mut self) -> Option<Vec<u8>> {
        self.out.pop_front()
    }

    /// Whether [`Pipe::finish`] has already run, which is how the raster tells a page that
    /// is over from one that is merely waiting for a row it has already been given.
    pub(crate) fn ended(&self) -> bool {
        self.end
    }

    /// The page has no more rows: level what was held for the measurement, and flush the
    /// blur's window.
    pub(crate) fn finish(&mut self) {
        if self.end {
            return;
        }
        self.end = true;
        self.measure();
        self.release();
        // The page's last row is the one the window still owes: every row above it was
        // finished by the row below arriving. It has no row below, so it stands in for one.
        if !self.win.is_empty() {
            let at = self.win.len() - 1;
            let above = at.saturating_sub(1);
            let mut blurred = vec![0u8; self.win[at].len()];
            vertical(
                &self.win[above],
                &self.win[at],
                &self.win[at],
                &mut blurred,
                self.sample,
            );
            self.out.push_back(blurred);
            self.win.clear();
        }
    }

    /// The head's counts turned into one table per channel.
    fn measure(&mut self) {
        let Some(head) = self.head.take() else {
            return;
        };
        let spans: Vec<(usize, usize)> = (0..self.channels)
            .map(|ch| {
                // Both of this pair stretch the tone scale, and a stretch of an already
                // stretched page is the tighter of the two ranges stretched to full. One
                // pass over the counts therefore gives the table that running the two
                // filters in either order would leave.
                // All three of these are the same operation at a different pinch: the tones the
                // page has, spread out to full black and white. Where a request names two, the
                // tighter of the two ranges is the one stretched, which is what running them in
                // either order would leave.
                let mut span: Option<(usize, usize)> = None;
                for (asked, share) in [
                    (self.level, 1),
                    (self.contrast, 5),
                    (self.curve, STRETCH_CLIP),
                ] {
                    if !asked {
                        continue;
                    }
                    let (lo, hi) = head.span(ch, share);
                    span = Some(match span {
                        None => (lo, hi),
                        Some((a, b)) => (a.max(lo), b.min(hi)),
                    });
                }
                span.unwrap_or((0, 255))
            })
            .collect();
        self.tables = Some(self.ramps(&spans));
    }

    /// The rows the head was holding, levelled and on their way out.
    fn release(&mut self) {
        for mut row in std::mem::take(&mut self.wait) {
            self.point(&mut row);
            self.forward(row);
        }
    }

    /// The tables one stretch per channel gives. `threshold` is a cut over the finished pixel,
    /// which is [`Pipe::point`]'s business rather than a table's, so it is not here.
    fn ramps(&self, spans: &[(usize, usize)]) -> Vec<[u8; 256]> {
        spans
            .iter()
            .map(|(lo, hi)| {
                let mut table = [0u8; 256];
                for (v, out) in table.iter_mut().enumerate() {
                    *out = stretch(v, *lo, *hi);
                }
                table
            })
            .collect()
    }

    /// A row through the tables, then through the cut if one was asked for. A sixteen-bit
    /// sample is levelled by its high byte and keeps its low one: a page that arrived at 16 bits
    /// has no business coming back at 8, and the depth is what the encoder was told to write.
    fn point(&self, row: &mut [u8]) {
        if let Some(tables) = self.tables.as_ref() {
            if self.sample == 1 {
                for (i, v) in row.iter_mut().enumerate() {
                    *v = tables[i % self.channels][usize::from(*v)];
                }
            } else {
                for (i, pair) in row.chunks_mut(2).enumerate() {
                    pair[0] = tables[i % self.channels][usize::from(pair[0])];
                }
            }
        }
        if self.binary {
            self.binarize(row);
        }
    }

    /// Each channel of each pixel against its own copy of [`BINARY_CUT`], which is the literal
    /// reading of upstream's `-channel RGB -threshold 80%` and the reason its preview of a colour
    /// page is saturated rather than grey: a blue heading has a bright blue channel, so it is the
    /// blue that survives as ink. Deciding on the pixel's intensity instead — the tempting
    /// "binarization should be black on white" — lands on the opposite answer for exactly that
    /// reason, and it is what upstream does *not* render.
    fn binarize(&self, row: &mut [u8]) {
        for sample in row.chunks_mut(self.sample) {
            let ink = if sample[0] >= BINARY_CUT { 255 } else { 0 };
            sample[0] = ink;
            if self.sample == 2 {
                // A binarized sample has no shades left to carry: it is dark or light whole.
                sample[1] = ink;
            }
        }
    }

    /// A levelled row on its way out, through the blur's window if there is one.
    ///
    /// The window is the last two rows, so a row is finished by the one below it arriving:
    /// three rows in, one out, and the page comes back exactly as long as it went in.
    fn forward(&mut self, mut row: Vec<u8>) {
        if !self.blur {
            self.out.push_back(row);
            return;
        }
        horizontal(&mut row, self.sample, self.channels);
        let mut done: Option<Vec<u8>> = None;
        if !self.win.is_empty() {
            let at = self.win.len() - 1;
            // The top of the page has no row above it, so its own row stands in.
            let above = at.saturating_sub(1);
            let mut blurred = vec![0u8; self.win[at].len()];
            vertical(
                &self.win[above],
                &self.win[at],
                &row,
                &mut blurred,
                self.sample,
            );
            done = Some(blurred);
        }
        if self.win.len() == 2 {
            self.win.pop_front();
        }
        self.win.push_back(row);
        if let Some(blurred) = done {
            self.out.push_back(blurred);
        }
    }
}

impl Head {
    /// Count one row's samples. A bin is a sample's high byte whatever the depth, since SANE
    /// sends 16-bit samples most-significant byte first.
    fn add(&mut self, row: &[u8], sample: usize, channels: usize) {
        for (i, chunk) in row.chunks(sample).enumerate() {
            let bins = &mut self.bins[i % channels];
            let bin = usize::from(chunk[0]);
            bins[bin] = bins[bin].saturating_add(1);
        }
    }

    /// The first and last bin that hold their share of the page, with what sits outside them
    /// pinched off. `share` is thousandths of *this channel's* samples on each side, so `1` is
    /// one pixel in a thousand and `5` is half a percent.
    ///
    /// Per channel rather than per page, because a colour page puts three samples into every
    /// pixel: a share of the samples the head counted would pinch three times what the name says
    /// and pull the paper of a bright sheet down into the ink.
    ///
    /// Neither is zero because a single speck of dust at the bottom of the histogram is
    /// enough to hold a whole page flat, which is the failure a person reads as "the filter
    /// did nothing". ImageMagick's `-auto-level` is the exact minimum and maximum and
    /// `-contrast-stretch 0.5%x0.5%` is the pair five times wider; these two names are those
    /// two, with the same pinch added to the first.
    fn span(&self, ch: usize, share: u64) -> (usize, usize) {
        let bins = &self.bins[ch];
        let across: u64 = bins.iter().map(|c| u64::from(*c)).sum();
        let cut = across.max(1) * share / 1000;
        let mut lo = 0;
        let mut run = 0;
        for (i, count) in bins.iter().enumerate() {
            run += u64::from(*count);
            if run > cut {
                lo = i;
                break;
            }
        }
        let mut hi = 255;
        run = 0;
        for (i, count) in bins.iter().enumerate().rev() {
            run += u64::from(*count);
            if run > cut {
                hi = i;
                break;
            }
        }
        (lo, hi.max(lo))
    }
}

/// `v` moved so that `lo` is black and `hi` is white, clamped at both ends.
fn stretch(v: usize, lo: usize, hi: usize) -> u8 {
    if hi <= lo {
        return v as u8;
    }
    let span = (hi - lo) as u32;
    let over = v.saturating_sub(lo) as u32;
    u8::try_from((over * 255 + span / 2) / span).unwrap_or(u8::MAX)
}

/// One sample, most-significant byte first, at the `i`th sample of the row.
fn get(row: &[u8], sample: usize, i: usize) -> u32 {
    let at = i * sample;
    if sample == 1 {
        return u32::from(row[at]);
    }
    (u32::from(row[at]) << 8) | u32::from(row[at + 1])
}

/// One sample back where it came from.
fn put(row: &mut [u8], sample: usize, i: usize, v: u32) {
    let at = i * sample;
    if sample == 1 {
        row[at] = v as u8;
        return;
    }
    row[at] = (v >> 8) as u8;
    row[at + 1] = v as u8;
}

/// Across a row: each sample averaged 1-2-1 with the same channel in the pixels either side,
/// and the edge pixel's own sample standing in for the pixel outside the page.
fn horizontal(row: &mut [u8], sample: usize, channels: usize) {
    let before = row.to_vec();
    let wide = before.len() / (sample * channels);
    for x in 0..wide {
        for channel in 0..channels {
            let at = x * channels + channel;
            let here = get(&before, sample, at);
            let left = if x > 0 {
                get(&before, sample, at - channels)
            } else {
                here
            };
            let right = if x + 1 < wide {
                get(&before, sample, at + channels)
            } else {
                here
            };
            put(row, sample, at, (left + 2 * here + right + 2) / 4);
        }
    }
}

/// Down the column of three rows: the same kernel, with the rows above and below.
fn vertical(above: &[u8], at: &[u8], below: &[u8], row: &mut [u8], sample: usize) {
    for i in 0..at.len() / sample {
        let sum = get(above, sample, i) + 2 * get(at, sample, i) + get(below, sample, i);
        put(row, sample, i, (sum + 2) / 4);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::Raster;
    use std::io::{Cursor, Read};

    /// A page through the named filters, one vector of samples per row.
    fn page(format: Format, rows: &[Vec<u8>], asked: &[Filter]) -> Vec<Vec<u8>> {
        let wide = rows
            .first()
            .map(|r| samples_across(format, r).max(1))
            .unwrap_or(0) as u32;
        let bytes: Vec<u8> = rows.iter().flat_map(|r| r.iter().copied()).collect();
        let geom = Geometry::new(wide, rows.len() as i32, format, 0);
        let mut raster = Raster::new(Cursor::new(bytes), geom).with_filters(asked);
        let mut out = Vec::new();
        let mut row = Vec::new();
        while raster.next_row(&mut row).unwrap() {
            out.push(row.clone());
        }
        out
    }

    /// How many samples sit across a row of this format, which is the width the geometry
    /// is built from: a lineart row is eight pixels to the byte.
    fn samples_across(format: Format, row: &[u8]) -> usize {
        let step = usize::from(format.bits_per_sample()) / 8 * format.channels();
        if step == 0 {
            row.len() * 8
        } else {
            row.len() / step
        }
    }

    #[test]
    fn the_names_a_page_can_send_are_the_five_its_labels_have() {
        let (asked, unknown) = resolve(&["blur", "auto-level", "blur"]);
        assert_eq!(asked, vec![Filter::AutoLevel, Filter::Blur]);
        assert!(unknown.is_empty(), "a chosen filter is not unknown");
        // The order the request gave them is not the order they run in, and a name that
        // has no filter behind it has to be said out loud rather than ignored.
        let (asked, unknown) = resolve(&["descreen", "Threshold"]);
        assert_eq!(asked, vec![Filter::Threshold]);
        assert_eq!(unknown, vec!["descreen".to_string()]);
    }

    #[test]
    fn threshold_cuts_at_four_fifths_of_the_tone_scale() {
        let got = page(
            Format::Gray8,
            &[vec![0u8, 127, 204, 205, 255]],
            &[Filter::Threshold],
        );
        assert_eq!(got, vec![vec![0u8, 0, 0, 255, 255]]);
    }

    #[test]
    fn threshold_of_a_colour_page_cuts_each_channel_and_keeps_the_hue() {
        // The blue heading of the sheet on the glass. `-channel RGB -threshold 80%` is a cut per
        // channel, and that is the whole reason a colour page keeps its ink: the blue heading is
        // ink *in the blue channel*, so blue is the one that survives. Deciding on the pixel's
        // intensity instead — the tempting "a binarization is black on white" — takes the colour
        // out of a page that was never asked to lose it.
        let row = vec![100u8, 100, 230, 100, 230, 100, 245, 245, 245, 30, 30, 30];
        let got = page(Format::Rgb8, &[row], &[Filter::Threshold]);
        assert_eq!(
            got[0],
            vec![0u8, 0, 255, 0, 255, 0, 255, 255, 255, 0, 0, 0],
            "blue ink, green ink, paper, black ink — each channel cut against its own value"
        );
    }

    #[test]
    fn threshold_of_a_bright_page_leaves_the_text_rather_than_the_paper() {
        // The shape a scan of a printed page actually has: paper at 244, and strokes the lamp
        // smears into 140–203 at 100 dpi. Cut at half the scale this row has no ink in it at all.
        let row = vec![140u8, 160, 175, 190, 200, 203, 210, 224, 244, 250, 255];
        let got = page(Format::Gray8, &[row], &[Filter::Threshold]);
        assert_eq!(
            got[0],
            vec![0u8, 0, 0, 0, 0, 0, 255, 255, 255, 255, 255],
            "the six strokes become ink, the five paper tones stay paper"
        );
    }

    #[test]
    fn more_contrast_still_thickens_the_strokes_under_a_cut() {
        // 0.2.4 gated this off because upstream's `+contrast` sits after his cut, where it is a
        // no-op. The page said otherwise: cut alone came back ink 5.97 % against 9.94 % stretched
        // first, at the same hue share, and the denser one is what the owner asked for — 「发虚」 is
        // the thin stroke, not the speckle that comes with it. A cut asked for is not a reason to
        // skip the stretch.
        let rows = vec![
            vec![150u8, 190, 204, 230, 245, 250],
            vec![160u8, 200, 205, 210, 240, 252],
        ];
        let together = page(Format::Gray8, &rows, &[Filter::MoreContrast, Filter::Threshold]);
        let cut = page(Format::Gray8, &rows, &[Filter::Threshold]);
        assert_ne!(together, cut, "阈值 asked does not skip the stretch");
        assert_eq!(
            together[0],
            vec![0u8, 0, 0, 0, 255, 255],
            "and the mid tone lands in the ink"
        );
        assert_eq!(
            cut[0],
            vec![0u8, 0, 0, 255, 255, 255],
            "where the plain cut leaves it paper"
        );
    }

    #[test]
    fn auto_level_spreads_the_range_it_counted() {
        let rows = vec![vec![100u8, 200, 150, 128]; 2];
        let got = page(Format::Gray8, &rows, &[Filter::AutoLevel]);
        // 100 is the darkest and 200 the lightest sample the page has, so they become
        // black and white and the two between land where the straight line says.
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], vec![0u8, 255, 128, 71]);
        assert_eq!(got[1], got[0]);
    }

    #[test]
    fn more_contrast_is_the_stretch_it_names() {
        // A hundred samples, one per tone, so two percent off each end is the first three and the
        // last three: the span asked to spread is 2..=97, and anything outside it clamps to it.
        let row: Vec<u8> = (0..100u32).map(|v| v as u8).collect();
        let got = page(Format::Gray8, &[row], &[Filter::MoreContrast]);
        assert_eq!(
            (got[0][0], got[0][2], got[0][50], got[0][97], got[0][99]),
            (0, 0, 129, 255, 255),
            "2..=97 spread to full, the pinched ends clamped"
        );
    }

    #[test]
    fn more_contrast_darkens_the_strokes_of_a_bright_page() {
        // The failure the box showed, and why this is a stretch rather than a curve: a scanned
        // sheet sits between 160 and 245, and a curve pivoted on the middle of the tone scale
        // moves both of those *up*, so ink came back lighter than it went in. Two percent of this
        // page is the dust at 30, which leaves 160..=245 to spread: ink to black, paper to white.
        let mut row = vec![30u8, 30];
        row.extend(std::iter::repeat(160).take(8));
        row.extend(std::iter::repeat(245).take(90));
        let got = page(Format::Gray8, &[row], &[Filter::MoreContrast]);
        assert_eq!(
            (got[0][0], got[0][2], got[0][10]),
            (0, 0, 255),
            "dust and ink to black, paper to white"
        );
    }

    #[test]
    fn more_contrast_pinches_each_channel_rather_than_the_page() {
        // Four percent of the red channel is dust and the rest is a flat mid tone, so two percent
        // off each end leaves 0..=200 to spread and the tone goes to white. Counted against the
        // samples of all three channels the pinch is six percent, which swallows the dust, and the
        // flat channels go degenerate the same way — a page that comes back untouched.
        let mut rows: Vec<Vec<u8>> = vec![vec![0u8, 200, 200]; 4];
        rows.extend(std::iter::repeat(vec![200u8, 200, 200]).take(96));
        let got = page(Format::Rgb8, &rows, &[Filter::MoreContrast]);
        assert_eq!(got[0], vec![0u8, 200, 200], "the dust stays black");
        assert_eq!(
            got[4], vec![255u8, 200, 200],
            "red reaches white and the channels with no spread stay where they were"
        );
    }

    #[test]
    fn two_stretches_compose_into_the_tighter_one() {
        // One sample at each end of the scale, and a page of ordinary tones between 20 and
        // 235. `auto-level` alone is held flat by the two outliers; asked for together,
        // the half-percent clip wins, whichever order the client named them in.
        let mut values = vec![0u8];
        values.extend(20u8..=235);
        values.push(255);
        let rows = vec![values.clone()];
        let flat = page(Format::Gray8, &rows, &[Filter::AutoLevel]);
        let clipped = page(Format::Gray8, &rows, &[Filter::AutoContrast]);
        let both = page(
            Format::Gray8,
            &rows,
            &[Filter::AutoContrast, Filter::AutoLevel],
        );
        assert_eq!(flat[0], values, "a page flat means a page untouched");
        assert_eq!(both, clipped);
        assert_ne!(clipped[0], values);
    }

    #[test]
    fn blur_softens_a_dot_and_leaves_the_page_its_own_length() {
        let rows: Vec<Vec<u8>> = vec![
            vec![0u8, 0, 0],
            vec![0, 0, 0],
            vec![0, 255, 0],
            vec![0, 0, 0],
            vec![0, 0, 0],
        ];
        let got = page(Format::Gray8, &rows, &[Filter::Blur]);
        assert_eq!(
            got,
            vec![
                vec![0u8, 0, 0],
                vec![16, 32, 16],
                vec![32, 64, 32],
                vec![16, 32, 16],
                vec![0, 0, 0],
            ],
            "the 1-2-1 kernel over 16, with the page's own edges standing in for the rows outside it"
        );
    }

    #[test]
    fn blur_counts_pixels_in_a_colour_row_rather_than_samples() {
        // Three samples to the pixel, so a walk that counts samples reaches one index past the
        // end of the row at the first pixel it should not have asked for. The box said
        // `index out of bounds: the len is 2550 but the index is 2550` — 2550 bytes of an 850
        // pixel colour row, and 850 * 3 is exactly where it read.
        let row = |b: [u8; 4]| -> Vec<u8> { b.iter().flat_map(|v| [0u8, 0, *v]).collect() };
        let rows: Vec<Vec<u8>> = vec![
            row([0, 0, 0, 0]),
            row([0, 0, 0, 0]),
            row([0, 0, 255, 0]),
            row([0, 0, 0, 0]),
            row([0, 0, 0, 0]),
        ];
        let got = page(Format::Rgb8, &rows, &[Filter::Blur]);
        assert_eq!(
            got,
            vec![
                row([0, 0, 0, 0]),
                row([0, 16, 32, 16]),
                row([0, 32, 64, 32]),
                row([0, 16, 32, 16]),
                row([0, 0, 0, 0]),
            ],
            "the same 1-2-1 the grey page gets, in the blue channel and only there"
        );
    }

    #[test]
    fn a_blur_does_not_read_past_the_window_it_was_given() {
        let bytes: Vec<u8> = (0..6u8).flat_map(|y| (0..4u8).map(move |x| x + y * 10)).collect();
        let mut raster = Raster::new(Cursor::new(bytes), Geometry::new(4, 6, Format::Gray8, 0))
            .crop(0, 0, 4, 2)
            .with_filters(&[Filter::Blur]);
        let mut rows = Vec::new();
        let mut row = Vec::new();
        while raster.next_row(&mut row).unwrap() {
            rows.push(row.clone());
        }
        assert_eq!(rows.len(), 2, "the window is the page");
        let mut rest = Vec::new();
        raster
            .into_inner()
            .read_to_end(&mut rest)
            .expect("the frame is still there");
        assert_eq!(rest.len(), 4 * 4, "and the rows under it were left on it");
    }

    #[test]
    fn a_page_too_big_to_hold_is_measured_from_its_head() {
        // Twice the head budget of samples, so nothing here works by holding the page.
        let wide = 1024usize;
        let tall = (HEAD / wide) * 2;
        let head: Vec<u8> = (0..wide)
            .map(|i| if i % 2 == 0 { 60u8 } else { 180 })
            .collect();
        let bytes: Vec<u8> = (0..tall)
            .flat_map(|y| {
                if y < HEAD / wide {
                    head.clone()
                } else {
                    vec![120u8; wide]
                }
            })
            .collect();
        let geom = Geometry::new(wide as u32, tall as i32, Format::Gray8, 0);
        let mut raster = Raster::new(Cursor::new(bytes), geom).with_filters(&[Filter::AutoLevel]);
        let mut got: Vec<Vec<u8>> = Vec::new();
        let mut row = Vec::new();
        while raster.next_row(&mut row).unwrap() {
            got.push(row.clone());
        }
        assert_eq!(got.len(), tall, "every row of the page came out");
        assert_eq!(
            (got[0][0], got[0][1]),
            (0u8, 255u8),
            "the head's darkest and lightest tones spread to the ends"
        );
        assert!(
            got[HEAD / wide..].iter().all(|r| r == &vec![128u8; wide]),
            "and the rest of the page is levelled by the same table"
        );
    }

    #[test]
    fn a_lineart_page_has_no_tone_scale_to_work_on() {
        let rows = vec![vec![0b1010_1010u8], vec![0b0101_0101]];
        assert_eq!(page(Format::Mono1, &rows, &Filter::ALL), rows);
    }

    #[test]
    fn a_binarized_sixteen_bit_sample_is_dark_or_light_whole() {
        let rows = vec![vec![0x00u8, 0x40, 0xFF, 0x40]];
        let got = page(Format::Gray16, &rows, &[Filter::Threshold]);
        assert_eq!(got, vec![vec![0u8, 0, 0xFF, 0xFF]]);
    }

    #[test]
    fn a_sixteen_bit_page_keeps_its_depth_and_its_low_byte() {
        // One Rgb16 pixel a row, the same two tones swapped: each channel gets its own
        // table, and the byte underneath the one that was measured stays where it was.
        let rows = vec![
            vec![0x64u8, 0x11, 0xC8, 0x22, 0x64, 0x33],
            vec![0xC8, 0x55, 0x64, 0x66, 0xC8, 0x77],
        ];
        let got = page(Format::Rgb16, &rows, &[Filter::AutoLevel]);
        assert_eq!(
            got,
            vec![
                vec![0x00u8, 0x11, 0xFF, 0x22, 0x00, 0x33],
                vec![0xFF, 0x55, 0x00, 0x66, 0xFF, 0x77],
            ],
        );
    }
}
