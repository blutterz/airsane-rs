//! What a client asked for, and what that means for the device.
//!
//! eSCL speaks in hundredths of a millimetre and in page names; SANE speaks in
//! whatever unit the backend's option descriptor carries — millimetres for
//! `epsonscan2`, pixels for `epsonds`, sometimes nothing but a range with no unit
//! at all. This module is the whole translation, and it is deliberately pure: a
//! wrong number here is a scan of the wrong size, and the only way to notice is to
//! test it against the models M1 recorded from the real devices.
//!
//! Nothing in here rejects a request. A client that names a page this device
//! cannot feed, a resolution it does not offer, or a mode it has never heard of
//! gets the nearest thing it can have and a note in `notes` — the alternative is a
//! failed scan, which reads to the user exactly like a broken scanner.

use crate::scanner::Model;
use crate::xml;
use airsane_encode::filters::Filter;
use airsane_encode::tiff::Compression;
use airsane_sane::{Constraint, Kind, OptionDescriptor, Unit, Value};

/// Paper sizes, in millimetres, under the names eSCL sends.
///
/// The names are matched after normalisation, so `8,5x11`, `8.5x11in` and
/// `Is_B4` all land where the client meant them to.
const PAGES: &[(&str, f64, f64)] = &[
    ("a3", 297.0, 420.0),
    ("a4", 210.0, 297.0),
    ("a5", 148.0, 210.0),
    ("b4", 250.0, 353.0),
    ("b5", 176.0, 250.0),
    ("jisb4", 257.0, 364.0),
    ("jisb5", 182.0, 257.0),
    ("letter", 215.9, 279.4),
    ("8.5x11", 215.9, 279.4),
    ("legal", 215.9, 355.6),
    ("8.5x14", 215.9, 355.6),
    ("statement", 140.0, 215.9),
    ("executive", 184.1, 266.7),
    ("oficio", 215.9, 342.9),
    ("4x6", 101.6, 152.4),
    ("5x7", 127.0, 177.8),
    ("8x10", 203.2, 254.0),
    ("10x15", 254.0, 381.0),
    ("photo", 101.6, 152.4),
];

/// A scan area, in millimetres from the top-left of the glass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

/// What the request asked for, before it is matched against a device.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Settings {
    /// `pwg:ColorMode`, or the standard's `scan:ColorSpace` when no mode was named —
    /// the same request, one of them with the depth glued to the end of the word.
    pub color: Option<String>,
    /// `scan:BitsPerChannel`, the depth half of what `ColorMode` says in one word
    /// (`Grayscale8`, `BlackAndWhite1`).
    pub depth: Option<f64>,
    /// `pwg:ScanResolution`, or the IPP spellings `pwg:XResolution`/`pwg:YResolution`, in
    /// dots per inch. One number, because the backends here have one `resolution` option.
    pub dpi: Option<f64>,
    /// `pwg:PageSize`, as the client spelled it.
    pub page: Option<String>,
    /// `psk:XOffset`/`pwg:Left`, `psk:YOffset`/`pwg:Top`, `psk:Width`, `psk:Height`,
    /// in whatever unit `units` says they are in.
    pub area: Option<(f64, f64, f64, f64)>,
    /// `psk:ContentRegionUnits`, which is the only thing that says what the four
    /// numbers above mean.
    pub units: Option<String>,
    /// The standard's `<scan:ScanArea>`: `pwg:TopLeftX`/`TopLeftY`/`BottomRightX`/
    /// `BottomRightY`, the same box said with two opposite corners instead of a corner and
    /// a size. Kept apart from `area` because they arrive as four independent elements and
    /// a width is a difference that cannot be taken until both of its corners have.
    pub region: Option<(f64, f64, f64, f64)>,
    /// `pwg:InputSlot`, when it names a tray.
    pub slot: Option<String>,
    /// `pwg:DocumentFormat`, or the Mopria spelling `scan:DocumentFormatExt`.
    pub format: Option<String>,
    /// `pwg:Duplex`, on anything but `None`.
    pub duplex: bool,
    /// `psk:Quality`, 1..=100. Not an eSCL element but ours: the standard names a format
    /// and no word for how hard to compress it, and the page needs one.
    pub quality: Option<u8>,
    /// Which TIFF. Only a TIFF document reads it: the JPEG and PNG paths have one encoding
    /// each, and a PDF holds either the JPEG bytes or the rows themselves. It arrives as the
    /// `compress=` parameter of the format name, or as the half of the built-in page's
    /// pipeline name that says `uncompressed` rather than `lzw-compressed`.
    pub compression: Option<Compression>,
    /// A PDF's page is the scan's own rows rather than a JPEG of them. Only the half of a
    /// pipeline name inside parentheses asks for it — `PDF (TIF | @:pipeline.uncompressed)` —
    /// because that is the part that says what the page inside the container is. eSCL's
    /// `application/pdf` has no such word and gets the JPEG page, which is what every client
    /// in the field has always opened. See the field of the same name on `Wanted`.
    pub lossless: bool,
    /// The page's brightness slider, on the device's own scale. Like `quality`, not an eSCL
    /// element — the standard has no word for it — so this is ours, and it reaches the
    /// backend's `brightness` option when the backend has one.
    pub brightness: Option<f64>,
    /// The contrast slider, in the same shape as `brightness`.
    pub contrast: Option<f64>,
    /// The threshold slider, on the device's scale again (`--threshold` is 0..255 here). It is
    /// not the filter the other implementation's `filter.threshold` names: that one runs over
    /// the finished page through ImageMagick, this one is the backend's own binarization and
    /// costs nothing. The filter of that name is in `filters` and runs over the rows.
    pub threshold: Option<f64>,
    /// The rotation, in the device's own words (`"90 degrees"`). An enum rather than a number
    /// because which angles exist is the backend's decision, and one it does not have is named
    /// in `notes` instead of being approximated by turning the pixels here — there is no decoder
    /// in this build to turn them with.
    pub rotate: Option<String>,
    /// Not a request any client can make, because nothing in eSCL asks for a small copy:
    /// ours is set by the route that files the scan, which is the only one with somewhere
    /// to put it. See the field of the same name on `Wanted`.
    pub thumb: bool,
    /// Sample the batch dialog's wider copy as well, for the route that is going to show the
    /// sheet at the width of its card instead of listing it. Asked for by one caller only — a
    /// manual batch's press — for the same reason `thumb` is: nothing in eSCL asks for either.
    pub press: bool,
    /// Keep the whole page unfiltered as it goes past, so the caller can re-filter it without
    /// asking the lamp again. Asked for by the preview route alone: at a scan's own resolution
    /// the copy is a hundred times the size, and a kept file is not something to redraw.
    pub raw: bool,
    /// The filters to run over the rows, in the order the client named them. Nothing in eSCL
    /// asks for one, so an XML ticket leaves this empty; `filters::resolve` fills it for our
    /// own page, and it is the resolved list rather than the raw names because a name with no
    /// filter behind it has to reach the log instead of being dropped. See `Wanted::filters`.
    pub filters: Vec<Filter>,
    /// Elements that arrived and were not used, for the job's log line.
    pub ignored: Vec<String>,
}

/// Read a `ScanSettings` document.
///
/// There is no error to return: a body that is not XML yields an empty
/// `Settings`, which means "scan the way the device stands now" — the same answer
/// as a document that names nothing. A client that sends a *broken* request and
/// gets a 400 is a client whose scan button does nothing, and the bug report
/// reaches us as "the scanner is broken again".
pub fn settings(body: &[u8]) -> Settings {
    let mut s = Settings::default();
    let mut seen = Vec::new();
    for (name, text) in xml::elements(body) {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let used = match name.as_str() {
            "ColorMode" => {
                s.color = Some(text.to_string());
                true
            }
            // The standard's coarse word for the same request. `ColorMode` is the one
            // upstream reads and the one that says the depth (`Grayscale8`), so where a
            // ticket gives both this one stands back; where it gives only this, `Gray`
            // and `RGB` are enough to pick a family.
            "ColorSpace" => {
                if s.color.is_none() {
                    s.color = Some(text.to_string());
                }
                true
            }
            "BitsPerChannel" => {
                // 1, 8 and 16 are the depths a flatbed offers, and 1 is the one that
                // changes the family. Anything else is a number with no mode behind it, so
                // it stays on the list of elements that were dropped.
                s.depth = number(text).filter(|b| *b == 1.0 || *b == 8.0 || *b == 16.0);
                s.depth.is_some()
            }
            "ScanResolution" => {
                s.dpi = number(text);
                true
            }
            // Three spellings of one request: `pwg:XResolution`/`pwg:YResolution` are
            // the IPP names, which is what AirSane's own page and the clients modelled
            // on it send, and `pwg:XY` is the standard's nested one —
            // `<scan:Resolution><pwg:XY>x y</pwg:XY></scan:Resolution>`. All three are
            // only a request when nothing has claimed `dpi` yet, because the backends
            // here have a single `resolution` option: a ticket that gives both axes, or
            // both the flat and the nested name, is asking for one resolution twice.
            // Two numbers in an `XY` and one kept is that same limit, not a lost wish:
            // 300×600 is not something this glass can be told.
            "XY" | "XResolution" | "YResolution" => {
                if s.dpi.is_none() {
                    s.dpi = number(text);
                }
                true
            }
            "PageSize" => {
                s.page = Some(text.to_string());
                true
            }
            "InputSlot" => {
                s.slot = Some(text.to_string());
                true
            }
            // The name upstream reads for a tray (`scanjob.cpp:302`), which is what
            // its own page and sane-airscan send. The standard spelling wins where a
            // ticket gives both, as it does for the two format names.
            "InputSource" => {
                if s.slot.is_none() {
                    s.slot = Some(text.to_string());
                }
                true
            }
            // The standard name wins over the Mopria one when a client sends
            // both, which the Windows driver does for a PDF job.
            "DocumentFormat" => {
                s.format = Some(text.to_string());
                s.compression = compression_of(text);
                true
            }
            "DocumentFormatExt" => {
                if s.format.is_none() {
                    s.format = Some(text.to_string());
                    s.compression = compression_of(text);
                }
                true
            }
            "Duplex" => {
                s.duplex = !matches!(
                    text.to_ascii_lowercase().replace('-', " ").trim(),
                    "" | "none" | "off" | "false" | "simplex"
                );
                true
            }
            "Quality" => {
                // Clamped rather than refused: the number reaches an encoder that clamps it
                // again, so 400 means the best this daemon can do and 0 the worst.
                s.quality = number(text).map(|q| q.round().clamp(1.0, 100.0) as u8);
                true
            }
            // Neither is an eSCL element — the standard has no word for a tone control —
            // but these are the names the page's sliders post, and the nearest thing to
            // what an IPP client reaches for. The device's scale is the one kept: a
            // backend that measures −100..100 is asked in −100..100.
            "Brightness" => {
                s.brightness = number(text);
                true
            }
            "Contrast" => {
                s.contrast = number(text);
                true
            }
            "Threshold" => {
                s.threshold = number(text);
                true
            }
            // The device's own words, so nothing is parsed: `90`, `90 degrees` and `Rotate90`
            // are three clients' guesses at one option, and the option list decides which of
            // them — if any — the backend has.
            "Rotate" => {
                s.rotate = Some(text.to_string());
                true
            }
            "XOffset" | "YOffset" | "Left" | "Top" | "Width" | "Height" => {
                let which = match name.as_str() {
                    "XOffset" | "Left" => 0,
                    "YOffset" | "Top" => 1,
                    "Width" => 2,
                    _ => 3,
                };
                s.area = Some(edge(s.area, which, text));
                true
            }
            "ContentRegionUnits" => {
                s.units = Some(text.to_string());
                true
            }
            // The two spellings of one box. These four are the standard's, and they are
            // corners rather than a corner and a size, so they wait in `region` until the
            // document has been read: `BottomRightX` arrives after `TopLeftX` as often as
            // before it, and a width taken too early is a negative number.
            "TopLeftX" | "TopLeftY" | "BottomRightX" | "BottomRightY" => {
                let which = match name.as_str() {
                    "TopLeftX" => 0,
                    "TopLeftY" => 1,
                    "BottomRightX" => 2,
                    _ => 3,
                };
                s.region = Some(edge(s.region, which, text));
                true
            }
            _ => false,
        };
        if !used {
            seen.push(name);
        }
    }
    // Two opposite corners become the corner-and-size the rest of this crate uses, in the
    // units `pwg:ContentRegionUnits` says — the same element qualifies the region whichever
    // spelling it is given, and 1/100 mm is what it means by default. Only a pair that
    // measures something: a lone corner names no box, and handing a zero size to `area`
    // would cost the ticket its `PageSize` as well. Where a ticket says the box twice, the
    // spelling that names a size is kept, because it is the one that cannot come out
    // negative.
    if let Some((x, y, right, bottom)) = s.region {
        let (width, height) = ((right - x).max(0.0), (bottom - y).max(0.0));
        if s.area.is_none() && (width > 0.0 || height > 0.0) {
            s.area = Some((x, y, width, height));
        }
    }
    // `OpticalResolution` restates a capability rather than asking for a setting,
    // and the layer/document-type elements describe what the ADF holds. Both are
    // recorded so the log can say what was dropped.
    s.ignored = seen;
    s
}

/// The `compress=` parameter of a format name, which is the one part of a
/// parameterised media type this daemon acts on: `image/tiff;compress=lzw` and
/// `image/tiff;compression=5` ask for the same page. A parameter it does not name is
/// left unsaid rather than refused — the client asked for TIFF, and this answers with
/// the TIFF that needs no room beyond one row.
fn compression_of(name: &str) -> Option<Compression> {
    for part in name.split(';').skip(1) {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        if !matches!(key.trim().to_ascii_lowercase().as_str(), "compress" | "compression") {
            continue;
        }
        let value = value
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_ascii_lowercase();
        return Some(match value.as_str() {
            "1" | "none" | "uncompressed" | "raw" => Compression::None,
            "5" | "lzw" => Compression::Lzw,
            "32773" | "packbits" | "rle" => Compression::PackBits,
            _ => return None,
        });
    }
    None
}

/// eSCL's four geometry elements are independent: a client may send a width and a
/// height without a corner, or a corner it wants kept from the preview. Missing
/// ones stay zero, which the page or the full area fills in later.
fn edge(have: Option<(f64, f64, f64, f64)>, which: usize, text: &str) -> (f64, f64, f64, f64) {
    let mut parts = have.unwrap_or((0.0, 0.0, 0.0, 0.0));
    let value = number(text).unwrap_or(0.0);
    match which {
        0 => parts.0 = value,
        1 => parts.1 = value,
        2 => parts.2 = value,
        _ => parts.3 = value,
    }
    parts
}

/// A number that may arrive with a unit stuck to it: `300`, `300dpi`, ` 300 `.
fn number(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    let digits = trimmed
        .find(|c: char| c.is_ascii_digit() || c == '-')
        .unwrap_or(0);
    let end = trimmed[digits..]
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .map_or(trimmed.len(), |p| digits + p);
    trimmed[digits..end].parse::<f64>().ok()
}

/// The device-side meaning of a request: strings this backend offers, a
/// resolution it can reach, and an area in millimetres.
#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    pub mode: Option<String>,
    pub dpi: Option<i32>,
    pub source: Option<String>,
    /// Whether the ticket is a feeder job, which is the whole difference between a
    /// page that ends a scan and a page after which there may be another.
    pub feeder: bool,
    pub area: Option<Area>,
    /// The encoder's compressibility, when the ticket cared. `None` is the daemon's own
    /// number, which is what every client that never heard of the element gets.
    pub quality: Option<u8>,
    /// Which TIFF, from the ticket. `None` is the uncompressed one, which is the answer that
    /// needs no memory beyond a row: the compressed codings hold a page's strips until the
    /// last one is measured, and a 1200 dpi colour page is a lot of megabytes on this box.
    pub compression: Option<Compression>,
    /// Whether a PDF is built around the scan's own rows or around a JPEG of them, carried
    /// through from the ticket. [`crate::scan`] refuses it for a frame that is one bit per
    /// sample: the predictor a lossless page leans on works on whole bytes, so a lineart scan
    /// has no lossless PDF to be given, and quietly answering with the JPEG one would be the
    /// lie the name exists to avoid.
    pub lossless: bool,
    /// The device's `brightness`, snapped to what its option takes. `None` is both "not
    /// asked for" and "the device has no such option" — the second is said in `notes`.
    pub brightness: Option<f64>,
    /// The device's `contrast`, in the same shape.
    pub contrast: Option<f64>,
    /// The device's `threshold`, in the same shape as the other two tone numbers.
    pub threshold: Option<f64>,
    /// The rotation, already one of the device's own strings or `None` — and, like `threshold`,
    /// `None` is either "not asked for" or "this device does not have it", the second said in
    /// `notes`.
    pub rotate: Option<String>,
    /// Sample a small copy of the page while it goes past the encoder, for the caller that
    /// files the scan and has no decoder to make one later. Off for a client that only
    /// wanted the bytes it asked for.
    pub thumb: bool,
    /// The wider copy a batch dialog shows, sampled from the same rows. Carried the same way
    /// `thumb` is, because it is the same kind of thing: a picture this daemon cannot make
    /// afterwards, so the request has to reach the pass over the rows.
    pub press: bool,
    /// Carry the whole unfiltered page out of the encoder, for the route that is going to run
    /// a different filter over it every time the page changes its mind. Carried the same way
    /// for the same reason: the pixels exist once, while the rows go past.
    pub raw: bool,
    /// The filters to run over the rows, in the order they run rather than the order they were
    /// named. Not matched against the model: these are the daemon's own pixels, so a device
    /// that has no `brightness` option still gets a page that is as bright as it was asked, and
    /// there is nothing to note when one is not available.
    pub filters: Vec<Filter>,
    /// What had to be given up, in the words a log line needs.
    pub notes: Vec<String>,
}

/// The names a backend gives a tray that feeds sheets. `pick_source` reaches these
/// same tokens from the other direction, so the two decisions cannot disagree — and
/// the page asks the same question when it decides what to warn a person about.
pub fn is_feeder(source: &str) -> bool {
    let name = source.to_ascii_lowercase().replace([' ', '-', '_'], "");
    ["adf", "feeder", "rear", "top", "auto"]
        .iter()
        .any(|token| name.contains(token))
}

/// Match a request against one device's model.
pub fn want(model: &Model, s: &Settings) -> Wanted {
    let mut w = Wanted {
        mode: None,
        dpi: None,
        source: None,
        feeder: false,
        area: None,
        quality: s.quality,
        compression: s.compression,
        lossless: s.lossless,
        brightness: None,
        contrast: None,
        threshold: None,
        rotate: None,
        thumb: s.thumb,
        press: s.press,
        raw: s.raw,
        filters: s.filters.clone(),
        notes: Vec::new(),
    };

    // `BitsPerChannel` is the other half of a mode name, and the half a client that read
    // the standard rather than the capabilities list has to work with: the capabilities say
    // `BlackAndWhite1` and it says `ColorSpace=Gray` plus `BitsPerChannel=1`, which is the
    // same page — a bit has no third thing to be. So one bit answers in the bitonal family
    // whatever the colorspace word promised, and asked on its own it is still a request.
    let asked = if s.depth == Some(1.0) {
        Some("Bitonal")
    } else {
        s.color.as_deref()
    };
    if let Some(asked) = asked {
        match pick_mode(&strings(model.option("mode")), asked) {
            // A name that had to be moved to another family is a downgrade the
            // caller should see: a grey scan asked for as colour is otherwise
            // invisible until someone compares the two. `RGB` becoming `Color`
            // is the same request in the backend's words, and says nothing.
            Some((mode, downgraded)) => {
                if downgraded {
                    w.notes.push(format!("no {asked} mode; using {mode}"));
                }
                w.mode = Some(mode);
            }
            None => w.notes.push(format!("no mode for {asked}")),
        }
    }
    // 8 and 16 choose no family, they ask the one just chosen for its deep variant. Most
    // backends here have no such name, and a page that came back at 8 bits when the ticket
    // said 16 is the kind of wrong that has to be said somewhere.
    if s.depth == Some(16.0) {
        if let Some(mode) = w.mode.clone() {
            if !mode.to_ascii_lowercase().contains("16") {
                w.notes
                    .push(format!("device offers no 16-bit mode; using {mode}"));
            }
        }
    }

    let sources = strings(model.option("source"));
    if let Some(asked) = &s.slot {
        match pick_source(&sources, asked) {
            Some(source) => w.source = Some(source),
            None => w.notes.push(format!("no source for {asked}")),
        }
    }
    // `scanjob.cpp:303-325`: a ticket that names no tray is a platen scan when the
    // device has one and a feeder scan when it has nothing else, and a feeder scan
    // is the kind that has a next page.
    w.feeder = match &w.source {
        Some(chosen) => is_feeder(chosen),
        None => !sources.is_empty() && sources.iter().all(|s| is_feeder(s)),
    };

    if let Some(asked) = s.dpi {
        match model
            .option("resolution")
            .and_then(|o| coerce(o, asked))
            .and_then(|v| v.as_f64())
        {
            Some(snapped) => {
                if (snapped - asked).abs() > 0.5 {
                    w.notes
                        .push(format!("{asked} dpi is not offered; using {snapped}"));
                }
                w.dpi = Some(snapped as i32);
            }
            None => w
                .notes
                .push(format!("device takes no resolution ({asked} dpi)")),
        }
    }

    // The two tone sliders. An emulated option on most flatbeds — `epsonscan2` gives
    // `brightness`/`contrast` over −100..100 for a scanner whose glass has no tone control
    // of its own — so the question of whether to write one is the device's, and a device
    // without it is named rather than quietly ignored.
    let brightness = tone(model, "brightness", s.brightness, &mut w.notes);
    let contrast = tone(model, "contrast", s.contrast, &mut w.notes);
    w.brightness = brightness;
    w.contrast = contrast;

    // The third tone number, and the one that only bites on a bitonal page: `epsonscan2` has
    // `threshold` over 0..255 whether the mode asks for one sample per pixel or eight, so a
    // grey scan takes the write and shows nothing of it. That is the device's arrangement
    // rather than this daemon's, and the slider is the device's own range.
    w.threshold = tone(model, "threshold", s.threshold, &mut w.notes);

    // No family fallback, unlike a mode name: 90 asked and 180 given is a page on its side,
    // which the person learns from the scan rather than from the log.
    if let Some(asked) = &s.rotate {
        match rotation(&strings(model.option("rotate")), asked) {
            Some(angle) => w.rotate = Some(angle),
            None => w.notes.push(format!("device takes no rotate ({asked})")),
        }
    }

    // Geometry is in millimetres, but the device may measure it in pixels, which
    // is a question about the resolution in effect: the one just asked for, or the
    // one the snapshot found on the device.
    let dpi = w
        .dpi
        .map(f64::from)
        .or_else(|| current(model, "resolution"))
        .unwrap_or(150.0);
    w.area = area(model, s, dpi, &mut w.notes);
    if !s.ignored.is_empty() {
        // An element nobody read is the one wrong answer that leaves no other trace: the
        // scan comes back, at the device's own defaults, and only the glass shows the
        // difference. `Version` and the capability restatements arrive here too, which is
        // the price of a line that means something when a client changes its mind.
        w.notes.push(format!(
            "not read from the ticket: {}",
            s.ignored.join(" ")
        ));
    }
    w
}

/// The value a device is set to, from the snapshot taken when it was described.
fn current(model: &Model, name: &str) -> Option<f64> {
    model
        .values
        .iter()
        .find(|(n, _)| n == name)
        .and_then(|(_, v)| v.as_f64())
}

/// One tone slider, asked for or not, snapped to the device's own scale. A device that
/// has no such option is named once in `notes`: the slider moved, the scan did not, and
/// that is the kind of wrong that no other trace in the log shows.
fn tone(model: &Model, name: &str, asked: Option<f64>, notes: &mut Vec<String>) -> Option<f64> {
    let asked = asked?;
    match model.option(name).and_then(|o| coerce(o, asked)) {
        Some(value) => value.as_f64(),
        None => {
            notes.push(format!("device takes no {name} ({asked})"));
            None
        }
    }
}

/// The option list's own spelling of an angle. `90`, `90deg` and `90 degrees` are one ask,
/// which is as far as the tolerance goes: the answer is always a string the device published,
/// because `sane_control_option` on a word it has never heard of is an `INVAL` in the middle of
/// a job.
fn rotation(allowed: &[String], asked: &str) -> Option<String> {
    let asked = angle(asked);
    allowed
        .iter()
        .find(|have| angle(have) == asked)
        .cloned()
}

/// The number of degrees a rotation option is worth, with whatever unit word it carries
/// stripped off. `Auto` has no number and keeps its word, which is what matches it to the
/// device's own `Auto`.
fn angle(text: &str) -> String {
    let folded = text.to_ascii_lowercase().replace([' ', '-', '_'], "");
    let bare = folded
        .trim_end_matches("degrees")
        .trim_end_matches("degree")
        .trim_end_matches("deg")
        .trim_end_matches('°');
    bare.to_string()
}

/// The option writes a job starts with, in the order that keeps the geometry
/// valid: the tray and the mode move the ranges, so they go first.
///
/// `presets` are `options.conf`'s keys for this device, and they go in twice —
/// once before the source and once after — because that is what upstream does
/// (`scanjob.cpp:620-627`, "options like page-height may only be active for some
/// sources, so apply device options again here"). What the client asked for still
/// wins over the file where the two name the same option, since the file's second
/// pass is ahead of `mode` and `resolution` rather than after them.
pub fn setup_writes(
    model: &Model,
    w: &Wanted,
    presets: &[(String, Value)],
) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    out.extend_from_slice(presets);
    if let Some(source) = &w.source {
        if model.option("source").is_some() {
            out.push(("source".to_string(), Value::Str(source.clone())));
        }
    }
    out.extend_from_slice(presets);
    if let Some(mode) = &w.mode {
        if model.option("mode").is_some() {
            out.push(("mode".to_string(), Value::Str(mode.clone())));
        }
    }
    if let Some(dpi) = w.dpi {
        if let Some(option) = model.option("resolution") {
            if let Some(value) = coerce(option, dpi as f64) {
                out.push(("resolution".to_string(), value));
            }
        }
    }
    // Before the tone numbers and before `geometry_writes` runs: the backend turns the page as
    // it acquires it, so an area written after the rotation is an area measured on the frame
    // that is coming. `want` has already matched the word against the device's own list.
    if let Some(angle) = &w.rotate {
        if model.option("rotate").is_some() {
            out.push(("rotate".to_string(), Value::Str(angle.clone())));
        }
    }
    // After the resolution, because that is the order the ranges are valid in: a backend
    // that emulates the tone options recomputes them when the mode changes, and a write
    // made against the old descriptor is a write the backend answers `SANE_STATUS_INVAL`
    // to. `want` has already refused a device that has no such option.
    for (name, asked) in [
        ("brightness", w.brightness),
        ("contrast", w.contrast),
        ("threshold", w.threshold),
    ] {
        let Some(asked) = asked else { continue };
        if let Some(value) = model.option(name).and_then(|o| coerce(o, asked)) {
            out.push((name.to_string(), value));
        }
    }
    out
}

/// `options.conf`'s keys as writes, with the ones this device cannot take named in
/// `notes` rather than dropped: a key that silently does nothing is how a file ends
/// up with three rules for a scanner that was renamed two years ago.
pub fn preset_writes(
    model: &Model,
    presets: &[(String, String)],
    notes: &mut Vec<String>,
) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for (name, text) in presets {
        let Some(option) = model.option(name) else {
            notes.push(format!("{name}={} is not an option of this device", text));
            continue;
        };
        let Some(value) = from_text(option, text) else {
            notes.push(format!("{name}={} cannot be written to it", text));
            continue;
        };
        out.push((name.clone(), value));
    }
    out
}

/// `sanecpp::option::set_value(index, const std::string&)`: the string is tried as a
/// string first and as a number second, so the value ends up in the option's own
/// kind. A button or a group takes neither, and is skipped the way upstream's
/// failed `sane_control_option` is. Where upstream reads `true` as the number `0`,
/// this says so instead of writing it — the file meant something by the word.
fn from_text(option: &OptionDescriptor, text: &str) -> Option<Value> {
    Some(match option.kind {
        Kind::Str => Value::Str(text.to_string()),
        Kind::Int => Value::Int(number(text)? as i32),
        Kind::Fixed => Value::Fixed(number(text)?),
        Kind::Bool => Value::Bool(number(text)? != 0.0),
        _ => return None,
    })
}

/// The four geometry writes, converted into whatever unit the backend uses.
///
/// This is called twice in a job's life: once from the model read at startup, and
/// once more after the mode and resolution are set, because a backend that reloads
/// its option model has by then moved the maximum scan area under us.
pub fn geometry_writes(model: &Model, w: &Wanted, dpi: f64) -> Vec<(String, Value)> {
    let Some(area) = w.area else {
        return Vec::new();
    };
    let corners = [
        ("tl-x", area.left),
        ("tl-y", area.top),
        ("br-x", area.left + area.width),
        ("br-y", area.top + area.height),
    ];
    let mut out = Vec::new();
    for (name, mm) in corners {
        let Some(option) = model.option(name) else {
            continue;
        };
        let Some(value) = coerce(option, to_unit(option, mm, dpi)) else {
            continue;
        };
        out.push((name.to_string(), value));
    }
    out
}

/// Millimetres into the unit this option's value is expressed in.
fn to_unit(option: &OptionDescriptor, mm: f64, dpi: f64) -> f64 {
    match option.unit {
        Unit::Pixel => (mm * dpi / 25.4).round(),
        _ => mm,
    }
}

/// Fit a number to an option's constraint, in that option's own kind.
fn coerce(option: &OptionDescriptor, want: f64) -> Option<Value> {
    let fitted = match &option.constraint {
        Constraint::Range { min, max, quant } => {
            let (lo, hi) = (min.as_f64()?, max.as_f64()?);
            let mut v = want.clamp(lo, hi);
            if let Some(step) = quant.as_ref().and_then(|q| q.as_f64()).filter(|q| *q > 0.0) {
                v = lo + ((want - lo) / step).round() * step;
                v = v.clamp(lo, hi);
            }
            v
        }
        Constraint::Values(values) => {
            let hits: Vec<f64> = values.iter().filter_map(|v| v.as_f64()).collect();
            if hits.is_empty() {
                return None;
            }
            nearest(hits, want)
        }
        _ => want,
    };
    match option.kind {
        Kind::Int => Some(Value::Int(fitted.round() as i32)),
        Kind::Fixed => Some(Value::Fixed(fitted)),
        _ => Some(Value::Int(fitted.round() as i32)),
    }
}

/// The closest value in a list, which is what a snapped step is.
fn nearest(steps: Vec<f64>, want: f64) -> f64 {
    steps
        .into_iter()
        .min_by(|a, b| {
            (a - want)
                .abs()
                .partial_cmp(&(b - want).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(want)
}

fn strings(option: Option<&OptionDescriptor>) -> Vec<String> {
    match option.map(|o| &o.constraint) {
        Some(Constraint::Strings(values)) => values.clone(),
        Some(Constraint::Values(values)) => values.iter().map(|v| v.display()).collect(),
        _ => Vec::new(),
    }
}

/// `pwg:ColorMode` is one of four names; backends call the same thing five
/// different things (`Monochrome`, `Lineart`, `Binary`, `Gray`, `Black & white`).
///
/// The second half of the answer is whether the family had to change, which is the
/// difference between a name we translated and a scan that came out grey.
fn pick_mode(allowed: &[String], asked: &str) -> Option<(String, bool)> {
    let folded = asked.to_ascii_lowercase().replace([' ', '-', '_'], "");
    if let Some(exact) = allowed
        .iter()
        .find(|v| v.to_ascii_lowercase().replace([' ', '-', '_'], "") == folded)
    {
        return Some((exact.clone(), false));
    }
    // `LineArRGB` is a colour mode whose name contains "line", so the colour words
    // are looked for before the bitonal ones.
    let (group, fallback): (&[&str], &str) =
        if folded.contains("rgb") || folded.contains("color") || folded.contains("colour") {
            (&["color", "colour", "rgb", "24"], "gray")
        } else if folded.contains("mono")
            || folded.contains("line")
            || folded.contains("binary")
            || folded.contains("bitonal")
            || folded.contains("bilevel")
            // `contains`, not the bare name: `BlackAndWhite1` is how the capabilities
            // spell the same request, with the depth glued on the end of it.
            || folded.contains("blackandwhite")
            || folded.contains("blackwhite")
            || folded == "bw"
        {
            (&["mono", "line", "binary", "bit"], "gray")
        } else if folded.contains("gray") || folded.contains("grey") || folded == "black" {
            (&["gray", "grey"], "mono")
        } else {
            (&["color", "colour", "rgb", "24"], "gray")
        };
    for token in group {
        if let Some(hit) = allowed.iter().find(|v| {
            v.to_ascii_lowercase()
                .replace([' ', '-'], "")
                .contains(token)
        }) {
            return Some((hit.clone(), false));
        }
    }
    // Nothing in the family: the closest thing the device has, rather than a
    // refused scan. A colour request on a grey-only scanner becomes a grey scan.
    let near = allowed
        .iter()
        .find(|v| v.to_ascii_lowercase().contains(fallback))
        .or_else(|| allowed.first())?;
    Some((near.clone(), true))
}

/// `pwg:InputSlot` names a tray; `source` names what the backend calls it.
fn pick_source(allowed: &[String], asked: &str) -> Option<String> {
    if allowed.is_empty() {
        return None;
    }
    let asked = asked.to_ascii_lowercase().replace([' ', '-', '_'], "");
    if let Some(exact) = allowed.iter().find(|v| v.to_ascii_lowercase() == asked) {
        return Some(exact.clone());
    }
    // `Platen` and `Feeder` are the two words eSCL has for a tray, and they are what
    // upstream advertises (`scanner.cpp:567,584`), so the glass has to be found by its
    // own name as well as by the ones a browser page happens to use.
    let want = if asked.contains("platen")
        || asked.contains("flatbed")
        || asked.contains("glass")
        || asked.contains("manual")
    {
        ["platen", "flatbed", "glass", "manual", "front"].to_vec()
    } else {
        ["adf", "feeder", "rear", "top", "auto"].to_vec()
    };
    for token in want {
        if let Some(hit) = allowed.iter().find(|v| {
            v.to_ascii_lowercase()
                .replace([' ', '-', '_'], "")
                .contains(token)
        }) {
            return Some(hit.clone());
        }
    }
    None
}

/// The area to scan, in millimetres: an explicit window wins, then a page name,
/// and neither is the full glass — a request that says nothing says the device's
/// own geometry, which is what the last job or the front panel left behind.
/// Millimetres in one unit of the ticket's geometry.
///
/// The named units come from IPP, and the one clients have been seen to name is
/// `escl:ThreeHundredthsOfInches`: the numbers are then dots on a 300 dpi grid, so
/// the millimetres they mean do not depend on the resolution the job asks for.
/// A ticket that says millimetres is taken at its word. With no element at all the
/// numbers are hundredths of a millimetre, which is what `sane-airscan` writes for
/// A4 (`21000`), and the reading that AirSane gets away without because a width
/// that large is clamped to the whole glass.
fn unit_mm(units: Option<&str>) -> f64 {
    let named = units.unwrap_or("").to_ascii_lowercase();
    if named.contains("threehundredthsofinches") {
        25.4 / 300.0
    } else if named.contains("millimeter") || named.contains("millimetre") {
        1.0
    } else {
        0.01
    }
}

fn area(model: &Model, s: &Settings, dpi: f64, notes: &mut Vec<String>) -> Option<Area> {
    let limits = geometry_limits(model, dpi)?;
    let per = unit_mm(s.units.as_deref());
    let (left, top, width, height) = match s.area {
        Some(parts) => (parts.0 * per, parts.1 * per, parts.2 * per, parts.3 * per),
        None => {
            let Some(page) = &s.page else {
                return None;
            };
            match paper(page) {
                Some((w, h)) => (0.0, 0.0, w, h),
                None => {
                    notes.push(format!("unknown page size {page}; using the full area"));
                    (limits.0, limits.1, limits.2 - limits.0, limits.3 - limits.1)
                }
            }
        }
    };
    if width <= 0.0 && height <= 0.0 {
        return None;
    }
    let Some(area) = fit(
        Area {
            left,
            top,
            width: if width > 0.0 { width } else { limits.2 - left },
            height: if height > 0.0 { height } else { limits.3 - top },
        },
        limits,
    ) else {
        notes.push(format!(
            "{}x{} mm at {}+{} does not fit {}x{} mm of glass",
            width.round(),
            height.round(),
            left.round(),
            top.round(),
            (limits.2 - limits.0).round(),
            (limits.3 - limits.1).round()
        ));
        return None;
    };
    if (area.width - width).abs() > 0.5 || (area.height - height).abs() > 0.5 {
        notes.push(format!(
            "{}x{} mm does not fit the glass; scanning {}x{} mm",
            width.round(),
            height.round(),
            area.width.round(),
            area.height.round()
        ));
    }
    Some(area)
}

/// The largest window the device will accept, as `(x0, y0, x1, y1)` in mm.
fn geometry_limits(model: &Model, dpi: f64) -> Option<(f64, f64, f64, f64)> {
    let edge = |x: &str, y: &str| -> Option<(f64, f64)> {
        let (lo, hi) = (model.option(x)?, model.option(y)?);
        let span = |o: &OptionDescriptor| match &o.constraint {
            Constraint::Range { min, max, .. } => {
                let (a, b) = (min.as_f64()?, max.as_f64()?);
                let scale = |v: f64| match o.unit {
                    Unit::Pixel => v * 25.4 / dpi.max(1.0),
                    _ => v,
                };
                Some((scale(a), scale(b)))
            }
            _ => None,
        };
        Some((span(lo)?.0, span(hi)?.1))
    };
    let (x0, x1) = edge("tl-x", "br-x")?;
    let (y0, y1) = edge("tl-y", "br-y")?;
    Some((x0, y0, x1, y1))
}

/// Move a window inside the glass without shrinking it more than necessary: the
/// corner goes first, because a client that asks for an offset scan usually means
/// the offset.
fn fit(area: Area, limits: (f64, f64, f64, f64)) -> Option<Area> {
    let (x0, y0, x1, y1) = limits;
    let mut out = area;
    out.width = out.width.min((x1 - x0).max(0.0));
    out.height = out.height.min((y1 - y0).max(0.0));
    out.left = area.left.clamp(x0, x1 - out.width);
    out.top = area.top.clamp(y0, y1 - out.height);
    if out.width <= 0.0 || out.height <= 0.0 {
        return None;
    }
    Some(out)
}

/// A page name as the normalised key of [`PAGES`].
fn paper(name: &str) -> Option<(f64, f64)> {
    let key = name
        .to_ascii_lowercase()
        .replace(',', ".")
        .replace([' ', '-', '_', '"'], "");
    if let Some((_, w, h)) = PAGES.iter().find(|(n, _, _)| *n == key.as_str()) {
        return Some((*w, *h));
    }
    // `8.5x11in`, `10x15cm`, `4x6`: the unit belongs to the name rather than to one
    // edge, and inches are what a client that says nothing means.
    let (scale, body) = if let Some(rest) = key.strip_suffix("cm") {
        (10.0, rest)
    } else if let Some(rest) = key.strip_suffix("mm") {
        (1.0, rest)
    } else {
        (
            25.4,
            key.strip_suffix("inch")
                .or_else(|| key.strip_suffix("in"))
                .unwrap_or(&key),
        )
    };
    let (a, b) = body.split_once('x')?;
    let (a, b): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
    Some((a * scale, b * scale))
}

/// What a job hands back. The names are the ones a client sends, not the ones
/// [`crate::scanner`] advertises, because both appear: `image/jpeg` from the
/// driver, `JPEG` from a browser page, `application/pdf` from Mopria.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doc {
    Jpeg,
    Png,
    /// Advertised since M2, encoded with the ADF work in M4.
    Pdf,
    /// #55: the lossless page a person asks for when a JPEG pass is one too many.
    Tiff,
}

impl Doc {
    /// The MIME type this job answers a `NextDocument` with, which is the same
    /// string the capabilities list.
    pub fn mime(self) -> &'static str {
        match self {
            Doc::Jpeg => crate::http::MIME_JPEG,
            Doc::Png => crate::http::MIME_PNG,
            Doc::Pdf => crate::http::MIME_PDF,
            Doc::Tiff => crate::http::MIME_TIFF,
        }
    }

    /// The name a filed page of this format is kept under. `tif` rather than `tiff` because
    /// that is what the other implementation's scans arrive as, and a person who opens both
    /// from the same folder should not have to wonder which is which.
    pub fn extension(self) -> &'static str {
        match self {
            Doc::Jpeg => "jpg",
            Doc::Png => "png",
            Doc::Pdf => "pdf",
            Doc::Tiff => "tif",
        }
    }

    /// Read one spelling of a format. `Err` is a format this daemon cannot
    /// produce, which upstream reports as `UnsupportedDocumentFormat`.
    pub fn parse(name: &str) -> Result<Doc, String> {
        // A parameter on the media type (`image/tiff;compress=lzw`) qualifies the
        // answer rather than naming another one, and `Settings::compression` is where
        // the only qualifier this daemon acts on is read.
        let key = name
            .split(';')
            .next()
            .unwrap_or(name)
            .to_ascii_lowercase()
            .trim()
            .trim_start_matches("image/")
            .trim_start_matches("application/")
            .to_string();
        match key.as_str() {
            "jpeg" | "jpg" | "jpe" => Ok(Doc::Jpeg),
            "png" => Ok(Doc::Png),
            "pdf" => Ok(Doc::Pdf),
            "tif" | "tiff" => Ok(Doc::Tiff),
            other => Err(other.to_string()),
        }
    }

    /// What the ticket asked for, falling back to what the `Accept:` header
    /// asked for, and to JPEG when the client named nothing. JPEG is the
    /// upstream default and the only format every client in the field decodes.
    pub fn wanted(s: &Settings, accept: Option<&str>) -> Result<Doc, String> {
        if let Some(name) = &s.format {
            return Doc::parse(name);
        }
        // A header is a list with weights; the first name that means anything
        // here is the one the client put first.
        if let Some(list) = accept {
            for entry in list.split(',') {
                // `image/png;q=0.9` names a format and then says how much it is
                // worth; the name is the part this cares about.
                let entry = entry.split(';').next().unwrap_or("").trim();
                if entry.is_empty() {
                    continue;
                }
                if let Ok(doc) = Doc::parse(entry) {
                    return Ok(doc);
                }
            }
            if !entry_is_wildcard(list) {
                return Err(list.to_string());
            }
        }
        Ok(Doc::Jpeg)
    }
}

/// `Accept: */*` is a client that has no opinion, not a client that wants a
/// format called `*`.
fn entry_is_wildcard(list: &str) -> bool {
    list.split(',')
        .map(str::trim)
        .any(|e| e == "*/*" || e == "*" || e.starts_with("*/*"))
}

#[cfg(test)]
mod tests;
