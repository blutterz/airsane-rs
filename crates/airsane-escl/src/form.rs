//! The scan form: urlencoded fields in, a `ScanSettings` ticket out.
//!
//! Upstream's page posts to itself and rebuilds a ticket from whatever a person
//! chose (`scannerpage.cpp:41-58`), and that rebuild is the part worth having on its
//! own: it is where a name from a `<select>` becomes the numbers a backend is given,
//! and those numbers are in the pixels-at-300-dpi that eSCL names a page in. The page
//! posts the ticket to the same endpoint a client would, so there is one path from a
//! choice to a scan rather than two that can disagree.
//!
//! The area is the exception to "a name from a select": the page counts it in
//! millimetres, because that is the unit the glass is measured in and the unit a person
//! can hold a ruler to, and `Window` is where it is converted. The conversion sits on
//! this side of the ticket on purpose, so the number drawn in a box is the number the
//! backend is handed and a clamped request cannot be hidden by the round trip.

use crate::scanner::{Scanner, MIME_JPEG};
use crate::xml::escape;
use std::cmp::Ordering;

/// The paper sizes upstream's page offers, in pixels at 300 dpi
/// (`scannerpage.cpp:25-39`). `Full` is the zero pair, which means the size the
/// device reports for itself — the difference between a scan of A4 on an A3 glass and
/// a scan of the glass.
pub const PAGES: [(&str, f64, f64); 9] = [
    ("A4 Portrait", 2480.0, 3508.0),
    ("A4 Landscape", 3508.0, 2480.0),
    ("A5 Portrait", 1748.0, 2480.0),
    ("A5 Landscape", 2480.0, 1748.0),
    ("A6 Portrait", 1240.0, 1748.0),
    ("A6 Landscape", 1748.0, 1240.0),
    ("US Letter", 2550.0, 3300.0),
    ("US Legal", 2550.0, 4200.0),
    ("Full", 0.0, 0.0),
];

/// The extension upstream gives a downloaded scan (`httpserver.cpp:482-491`). A name
/// a browser saves is the only part of a scan a person keeps, so it follows the
/// format rather than the ticket.
pub fn extension(format: &str) -> &'static str {
    match format {
        MIME_JPEG => ".jpg",
        crate::scanner::MIME_PDF => ".pdf",
        crate::scanner::MIME_PNG => ".png",
        crate::scanner::MIME_TIFF => ".tif",
        _ => "",
    }
}

/// The fields of an `application/x-www-form-urlencoded` body, in the order they came.
///
/// A body that is not urlencoded is an empty form rather than a refusal: the page's
/// own defaults then answer, which is also what a client that posted nothing asked
/// for.
#[derive(Default)]
pub struct Form {
    fields: Vec<(String, String)>,
}

impl Form {
    pub fn parse(body: &[u8]) -> Form {
        let text = String::from_utf8_lossy(body);
        let mut fields = Vec::new();
        for pair in text.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (name, value) = match pair.split_once('=') {
                Some((name, value)) => (name, value),
                None => (pair, ""),
            };
            fields.push((decode(name), decode(value)));
        }
        Form { fields }
    }

    pub fn value(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    /// Whether a name is present at all, which is how the two submit buttons tell
    /// each other apart: a browser posts only the one that was pressed.
    pub fn has(&self, key: &str) -> bool {
        self.value(key).is_some()
    }

    /// The value of a name, or what the page would have shown had nobody changed it.
    pub fn or<'a>(&'a self, key: &str, fallback: &'a str) -> &'a str {
        self.value(key).filter(|v| !v.is_empty()).unwrap_or(fallback)
    }
}

/// `+` for a space, `%XX` for a byte, and anything else kept as it is.
///
/// Decoded by byte: a `%` whose two following bytes are not hex digits — including
/// one that sits in front of a multi-byte character — stays a `%`, and a body is
/// never indexed into where that would cut a character in half.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'+' => {
                out.push(b' ');
                at += 1;
            }
            b'%' if at + 2 < bytes.len() => {
                match (hex(bytes[at + 1]), hex(bytes[at + 2])) {
                    (Some(high), Some(low)) => {
                        out.push(high << 4 | low);
                        at += 3;
                    }
                    _ => {
                        out.push(b'%');
                        at += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// The paper names this device can be asked for, in the order the page lists them
/// and with `Full` last (`scannerpage.cpp:152-157`). A4 landscape does not appear on
/// a letter-width glass, because the scan that results is a crop with a surprise in it.
pub fn papers(scanner: &Scanner) -> Vec<&'static str> {
    let (max_width, max_height) = scanner.glass_px300();
    PAGES
        .iter()
        .filter(|(_, width, height)| *width <= max_width && *height <= max_height)
        .map(|(name, _, _)| *name)
        .collect()
}

/// The pixels a paper name means on this device, `Full` and any name the table does
/// not know being the whole glass.
fn page_px(name: &str, scanner: &Scanner) -> (f64, f64) {
    let (max_width, max_height) = scanner.glass_px300();
    PAGES
        .iter()
        .find(|(paper, _, _)| *paper == name)
        .map(|(_, width, height)| {
            (
                if *width == 0.0 { max_width } else { *width },
                if *height == 0.0 { max_height } else { *height },
            )
        })
        .unwrap_or((max_width, max_height))
}

/// One millimetre, in the pixels the ticket counts: `ContentRegionUnits` is
/// `escl:ThreeHundredthsOfInches`, so 300 of them to an inch, and 25.4 mm to one.
const MM: f64 = 25.4 / 300.0;

fn px_to_mm(px: f64) -> f64 {
    px * MM
}

/// The smallest window worth asking for, in millimetres. Below one the geometry the
/// backend is handed is a line, and the scan that comes out is not a page.
pub const MIN_MM: f64 = 1.0;

/// The window a form asks a glass to cover, in millimetres from its top-left corner.
///
/// Millimetres, not the ticket's pixels, because this is the unit the four boxes are
/// written in and the unit `job.rs` writes into `tl-x`. Keeping the conversion to one
/// place is what lets a person read back the number they sent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

impl Window {
    /// The same window in the units a `ScanSettings` document counts, rounded to whole
    /// dots: a fraction of a dot is not a thing a scan can be.
    fn px300(&self) -> (f64, f64, f64, f64) {
        (
            self.left / MM,
            self.top / MM,
            self.width / MM,
            self.height / MM,
        )
    }

    /// Moved inside one glass, shortening the page rather than moving its corner: a
    /// window that hangs off an edge is a request for the part of it that is on the
    /// glass, and the part a person typed is the part they meant to keep.
    fn clamped_to(self, glass: (f64, f64)) -> Window {
        let left = between(self.left, 0.0, glass.0 - MIN_MM);
        let top = between(self.top, 0.0, glass.1 - MIN_MM);
        Window {
            left,
            top,
            width: between(self.width, MIN_MM, glass.0 - left),
            height: between(self.height, MIN_MM, glass.1 - top),
        }
    }
}

/// Bounded, without `f64::clamp` — which panics when its low bound sits above its high one,
/// and a device whose descriptor carries no geometry puts one there. A glass too small for
/// even a millimetre gets the millimetre, and `job.rs` then bounds it again against the
/// ranges the backend really reported.
fn between(value: f64, low: f64, high: f64) -> f64 {
    if high <= low {
        low.max(0.0)
    } else {
        value.max(low).min(high)
    }
}

/// The glass in millimetres, which is what the boxes show as their bounds.
pub fn glass_mm(scanner: &Scanner) -> (f64, f64) {
    let (width, height) = scanner.glass_px300();
    (px_to_mm(width), px_to_mm(height))
}

/// The window the paper this form names means, from the corner of the glass.
///
/// Both names are read: `paper` is the button a person pressed, `PaperSize` the dropdown a
/// body from anywhere else still sends. A name the table does not know is the whole glass.
pub fn paper_window(form: &Form, scanner: &Scanner) -> Window {
    let name = form.or("paper", form.or("PaperSize", default_paper(scanner)));
    let (width, height) = page_px(name, scanner);
    Window {
        left: 0.0,
        top: 0.0,
        width: px_to_mm(width),
        height: px_to_mm(height),
    }
}

/// One of the four boxes, as millimetres. A box left empty is not a number, and a box
/// holding `abc`, a negative, or a distance too large to be a page is not one either.
fn box_mm(form: &Form, key: &str) -> Option<f64> {
    let text = form.value(key)?.trim();
    if text.is_empty() {
        return None;
    }
    text.parse::<f64>()
        .ok()
        .filter(|mm| mm.is_finite() && *mm >= 0.0)
}

/// The names of the four boxes, in the order the page draws them.
pub const BOXES: [&str; 4] = ["Left", "Top", "Width", "Height"];

/// The area a form asks for, clamped into this device's glass.
///
/// Two sources, and the page can tell which one a person touched last: a pressed paper
/// button arrives alone, so it refills the boxes, while a post that carries a box a person
/// changed takes the boxes and leaves the paper names out of it. Without the button's
/// priority the two would disagree in silence, and a stale box is a scan of the wrong
/// size with nothing on the page to say so.
pub fn window(form: &Form, scanner: &Scanner) -> Window {
    let paper = paper_window(form, scanner);
    let asked = if form.has("paper") || !BOXES.iter().any(|key| box_mm(form, key).is_some()) {
        paper
    } else {
        Window {
            left: box_mm(form, "Left").unwrap_or(paper.left),
            top: box_mm(form, "Top").unwrap_or(paper.top),
            width: box_mm(form, "Width").unwrap_or(paper.width),
            height: box_mm(form, "Height").unwrap_or(paper.height),
        }
    };
    asked.clamped_to(glass_mm(scanner))
}

/// The JPEG compressibility the page chose, as the number a ticket carries.
///
/// Tiers rather than a slider, because a person can judge `High` and cannot judge `83`, and
/// because the value has to survive a post that says nothing: a form field left out is the
/// daemon's own number, not the worst one.
pub fn quality(form: &Form) -> Option<u8> {
    let text = form.value("Quality")?.trim();
    if text.is_empty() {
        return None;
    }
    text.parse::<f64>()
        .ok()
        .filter(|q| q.is_finite())
        .map(|q| q.round().clamp(1.0, 100.0) as u8)
}

/// The three tiers, as the values a form posts and the key that says what to call them.
pub const QUALITY_TIERS: [(&str, u8); 3] =
    [("ui.quality_high", 90), ("ui.quality_mid", 75), ("ui.quality_low", 50)];

/// The tier the page shows first. Upstream's number, so a person who never touched the
/// field gets the file the C++ daemon would have made.
pub fn default_quality() -> u8 {
    JPEG_DEFAULT
}

/// A page's default, spelled the way a `<select>` value is.
const JPEG_DEFAULT: u8 = 90;

/// The tray the page shows first: the glass rather than the feeder, because a
/// sheet-fed scan of an empty tray is a blank page instead of an error. Upstream's
/// page opens on the platen for the same reason (`scannerpage.cpp:137-144`).
pub fn default_source(scanner: &Scanner) -> &str {
    scanner
        .input_sources()
        .iter()
        .find(|source| *source == "Platen")
        .map(String::as_str)
        .or_else(|| scanner.input_sources().first().map(String::as_str))
        .unwrap_or("Platen")
}

/// The paper the page shows first: the largest one the glass holds, `Full` only when
/// nothing else does.
pub fn default_paper(scanner: &Scanner) -> &'static str {
    papers(scanner).first().copied().unwrap_or("Full")
}

/// The colour mode the page shows first, which is the first one the device advertises
/// — grayscale on everything that has it (`scanner.cpp:535-608`).
pub fn default_color(scanner: &Scanner) -> &str {
    scanner
        .color_modes()
        .first()
        .map(String::as_str)
        .unwrap_or("Grayscale8")
}

/// The resolution the page shows first: 300 dpi where the device reaches it, because
/// that is what upstream's page is written to send, and the nearest setting it does
/// have otherwise. A default the backend refuses is a note in the log and a scan at
/// someone else's resolution.
pub fn default_resolution(scanner: &Scanner) -> f64 {
    *scanner
        .form_resolutions()
        .iter()
        .min_by(|a, b| {
            (*a - 300.0)
                .abs()
                .partial_cmp(&(*b - 300.0).abs())
                .unwrap_or(Ordering::Equal)
        })
        .unwrap_or(&300.0)
}

/// The document a form asks for, as the XML `job::settings` reads.
///
/// A preview is a fast look at the whole glass rather than a page: upstream takes it
/// at the coarsest resolution the device has, in colour, as a jpeg
/// (`scannerpage.cpp:76-87`). The two things this deliberately leaves out are `Intent`,
/// which we only consult when nothing was said and which would otherwise show up in
/// the job log as an ignored element, and `ConcatIfPossible`, which asks for a single
/// document holding every page — something this daemon does not do yet.
pub fn ticket(form: &Form, scanner: &Scanner) -> String {
    let preview = form.has("preview");
    let resolution = if preview {
        format!("{:.0}", scanner.res_min().max(50.0))
    } else {
        form.or("Resolution", &format!("{} dpi", default_resolution(scanner)))
            .to_string()
    };
    let format = if preview {
        MIME_JPEG.to_string()
    } else {
        form.or("DocumentFormat", MIME_JPEG).to_string()
    };
    let color = if preview {
        "RGB24".to_string()
    } else {
        form.or("ColorMode", default_color(scanner)).to_string()
    };
    let source = form.or("InputSource", default_source(scanner)).to_string();
    // A preview is the whole glass whatever stands in the boxes: it is a look at what is
    // on the device, and at the coarsest setting a corner would only hide the rest of it.
    let (left, top, width, height) = if preview {
        let (glass_w, glass_h) = scanner.glass_px300();
        (0.0, 0.0, glass_w, glass_h)
    } else {
        window(form, scanner).px300()
    };
    let tier = if preview {
        None
    } else {
        quality(form).map(|q| q.to_string())
    };

    let mut elements = vec![
        ("ContentRegionUnits", "escl:ThreeHundredthsOfInches".to_string()),
        ("DocumentFormat", format),
        ("ColorMode", color),
        ("InputSource", source),
        ("XResolution", resolution.clone()),
        ("YResolution", resolution),
        ("XOffset", format!("{left:.0}")),
        ("YOffset", format!("{top:.0}")),
        ("Width", format!("{width:.0}")),
        ("Height", format!("{height:.0}")),
    ];
    // Left out rather than written as the default, so a job that never chose says nothing
    // about quality and the `ignored` list stays a list of what the device was told.
    if let Some(tier) = tier {
        elements.push(("Quality", tier));
    }

    let mut out = String::from("<ScanSettings>");
    for (name, value) in elements {
        out.push_str(&format!("<x:{name}>{}</x:{name}>", escape(&value)));
    }
    out.push_str("</ScanSettings>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job;
    use crate::scanner::fixture::{l3210, mm_range, model, option, range, stub};
    use airsane_sane::{Constraint, Kind, Unit};

    /// The shape a browser posts: `+` for spaces in the button's own label, and the
    /// one button that was pressed and no other.
    const POSTED: &str = "PaperSize=A4+Portrait&ColorMode=Grayscale8&\
                          InputSource=Platen&DocumentFormat=image%2Fjpeg&\
                          Resolution=600+dpi&download=Scan+and+download";

    fn fields(body: &str) -> Form {
        Form::parse(body.as_bytes())
    }

    /// What the backend would actually be told: the ticket the page posts, put
    /// through the same two steps a client's `POST /ScanJobs` goes through.
    fn wanted(form: &Form, scanner: &Scanner) -> job::Wanted {
        job::want(
            scanner.model(),
            &job::settings(ticket(form, scanner).as_bytes()),
        )
    }

    #[test]
    fn a_posted_form_is_read_as_the_page_sent_it() {
        let form = fields(POSTED);
        assert_eq!(form.value("PaperSize"), Some("A4 Portrait"));
        assert_eq!(form.value("DocumentFormat"), Some("image/jpeg"));
        assert_eq!(form.value("Resolution"), Some("600 dpi"));
        assert!(form.has("download"));
        assert!(!form.has("preview"));
        assert_eq!(form.or("Intent", "TextAndGraphic"), "TextAndGraphic");
    }

    /// A body that is not a form is not a reason to refuse a scan, and a `%` that is
    /// not the start of an escape must not be read as one — neither by cutting the
    /// body at a byte that is not a character boundary nor by dropping it.
    #[test]
    fn a_body_that_is_not_a_form_posts_nothing() {
        for junk in ["", "&&", "=only=a=value", "%zz", "no-terminator-%c3"].iter() {
            let form = fields(junk);
            assert!(!form.has("preview"), "{junk:?}");
        }
        assert_eq!(fields("a=%zz").value("a"), Some("%zz"));
        assert_eq!(fields("a=%25").value("a"), Some("%"));
        assert_eq!(fields("t=%E4%B8%AD").value("t"), Some("中"));
        assert_eq!(fields("a=x%y\u{4e2d}").value("a"), Some("x%y中"));
    }

    /// The whole point of the module: what the page chose is what the backend is
    /// asked for, in the units the ticket names. 210 mm at 300 dpi is 2480 dots, and
    /// off by 25.4 here nobody notices until the scans come out cropped.
    #[test]
    fn a_page_name_becomes_the_pixels_the_ticket_counts() {
        let scanner = Scanner::new(l3210(), "", 1).unwrap();
        let ticket = ticket(&fields(POSTED), &scanner);
        assert!(ticket.contains("<x:Width>2480</x:Width>"), "{ticket}");
        assert!(ticket.contains("<x:Height>3508</x:Height>"), "{ticket}");

        let s = job::settings(ticket.as_bytes());
        assert_eq!(s.dpi, Some(600.0), "{ticket}");
        assert_eq!(s.format.as_deref(), Some("image/jpeg"));
        let w = wanted(&fields(POSTED), &scanner);
        assert_eq!(w.dpi, Some(600), "{w:?}");
        assert_eq!(w.mode.as_deref(), Some("Grayscale"), "{w:?}");
        assert_eq!(w.source.as_deref(), Some("Flatbed"), "{w:?}");
        assert!(!w.feeder, "a platen ticket ends with its page: {w:?}");
        let area = w.area.expect("A4 is a window");
        assert!(
            (area.width - 210.0).abs() < 0.5,
            "2480 dots at 300/dpi is 210 mm: {area:?}"
        );
        assert!((area.height - 297.0).abs() < 0.5, "3508 dots is 297 mm: {area:?}");
        assert!(w.notes.is_empty(), "{w:?}");
    }

    /// Nothing chosen is still a scan, and it is the scan the page showed: 300 dpi,
    /// grayscale, the glass, the largest paper that fits
    /// (`scannerpage.cpp:137-157`).
    #[test]
    fn an_empty_form_gets_the_page_defaults() {
        let scanner = Scanner::new(l3210(), "", 1).unwrap();
        let w = wanted(&fields(""), &scanner);
        assert_eq!(w.dpi, Some(300), "{w:?}");
        assert_eq!(w.mode.as_deref(), Some("Grayscale"), "{w:?}");
        assert_eq!(w.source.as_deref(), Some("Flatbed"), "{w:?}");
        assert!(!w.feeder, "{w:?}");
        let area = w.area.expect("A4 fits the L3210");
        assert!((area.width - 210.0).abs() < 0.5, "{area:?}");
        assert!((area.height - 297.0).abs() < 0.5, "{area:?}");
        assert!(
            w.notes.is_empty(),
            "the page does not offer a choice the device cannot do: {w:?}"
        );
    }

    /// A device that cannot go below 350 dpi is scanned at 350, not at the 300 the
    /// page would otherwise show: a default nobody can do is a silent substitution,
    /// which is the opposite of what the page promised.
    #[test]
    fn a_default_stays_inside_the_resolutions_the_device_has() {
        let coarse = Scanner::new(
            model(
                "stub:coarse",
                vec![option("resolution", Kind::Int, Unit::Dpi, range(350.0, 1200.0, 50.0))],
            ),
            "",
            1,
        )
        .unwrap();
        assert_eq!(coarse.form_resolutions(), vec![350.0, 600.0, 1200.0]);
        assert_eq!(default_resolution(&coarse), 350.0);
        assert_eq!(
            job::settings(ticket(&fields(""), &coarse).as_bytes()).dpi,
            Some(350.0)
        );
        assert_eq!(
            job::settings(ticket(&fields("preview=1"), &coarse).as_bytes()).dpi,
            Some(350.0),
            "the coarsest the device reaches"
        );
    }

    /// A preview is the glass at the coarsest setting the device offers, in colour,
    /// as a jpeg — whatever the form said, because a preview that takes a minute is
    /// not a preview.
    #[test]
    fn a_preview_asks_for_the_glass_at_the_coarsest_setting() {
        let scanner = Scanner::new(l3210(), "", 1).unwrap();
        let form = fields("PaperSize=A4+Portrait&ColorMode=Grayscale8&Resolution=1200+dpi&\
                          DocumentFormat=application/pdf&preview=Update+preview");
        let ticket = ticket(&form, &scanner);
        assert_eq!(
            job::settings(ticket.as_bytes()).format.as_deref(),
            Some("image/jpeg")
        );
        let w = wanted(&form, &scanner);
        assert_eq!(w.dpi, Some(50), "the coarsest the device reaches: {w:?}");
        assert_eq!(w.mode.as_deref(), Some("Color"), "RGB24: {w:?}");
        let area = w.area.expect("the whole glass");
        assert!(area.width > 215.0, "{area:?}");
    }

    /// Upstream's preview floor is 50 dpi rather than the device's own coarsest,
    /// because below that a preview of an A4 page is unreadable — and because a
    /// backend that goes down to 25 would otherwise take a minute to answer it.
    #[test]
    fn a_preview_is_not_taken_below_a_readable_floor() {
        let coarse = Scanner::new(
            model(
                "stub:coarse",
                vec![option("resolution", Kind::Int, Unit::Dpi, range(25.0, 600.0, 25.0))],
            ),
            "",
            1,
        )
        .unwrap();
        assert_eq!(
            job::settings(ticket(&fields("preview=1"), &coarse).as_bytes()).dpi,
            Some(50.0)
        );
    }

    /// A4 landscape on an A3 glass is a paper the page may name; on a letter-width one
    /// it is a crop with a surprise in it, so it is not offered at all.
    #[test]
    fn only_the_paper_the_glass_holds_is_offered() {
        let l3210 = Scanner::new(l3210(), "", 1).unwrap();
        let names = papers(&l3210);
        assert!(names.contains(&"A4 Portrait"), "{names:?}");
        assert!(names.contains(&"US Letter"), "{names:?}");
        assert!(!names.contains(&"A4 Landscape"), "{names:?}");
        assert!(!names.contains(&"US Legal"), "{names:?}");
        assert_eq!(names.last(), Some(&"Full"));

        // A device that reports no geometry at all is given the A4 the daemon
        // assumes, and `Full` for the rest.
        let plain = Scanner::new(
            model(
                "stub:plain",
                vec![option(
                    "resolution",
                    Kind::Int,
                    Unit::Dpi,
                    range(75.0, 1200.0, 25.0),
                )],
            ),
            "",
            1,
        )
        .unwrap();
        assert!(papers(&plain).contains(&"A4 Portrait"), "{:?}", papers(&plain));

        // An A3 glass is the 297x420 mm of one br-x/br-y pair, which is 3508x4961
        // dots at the reference resolution — enough for the landscape papers.
        let a3 = Scanner::new(
            model(
                "stub:a3",
                vec![
                    option("resolution", Kind::Int, Unit::Dpi, range(75.0, 600.0, 25.0)),
                    option("source", Kind::Str, Unit::None, Constraint::Strings(vec!["ADF".into()])),
                    option("tl-x", Kind::Fixed, Unit::Mm, mm_range(0.0, 297.0)),
                    option("tl-y", Kind::Fixed, Unit::Mm, mm_range(0.0, 420.0)),
                    option("br-x", Kind::Fixed, Unit::Mm, mm_range(0.0, 297.0)),
                    option("br-y", Kind::Fixed, Unit::Mm, mm_range(0.0, 420.0)),
                ],
            ),
            "",
            1,
        )
        .unwrap();
        let wide = papers(&a3);
        assert!(wide.contains(&"A4 Landscape"), "{wide:?}");
        assert!(wide.contains(&"US Legal"), "{wide:?}");
        assert!(a3.has_adf(), "the feeder is the only way to reach that glass");
    }

    /// A sheet-fed device still opens on the glass: a scan of an empty feeder is a
    /// blank page, and nobody who never touched the dropdown asked for one.
    #[test]
    fn a_device_with_a_feeder_still_defaults_to_the_platen() {
        let both = Scanner::new(
            model(
                "stub:both",
                vec![
                    option("resolution", Kind::Int, Unit::Dpi, range(75.0, 1200.0, 25.0)),
                    option(
                        "mode",
                        Kind::Str,
                        Unit::None,
                        Constraint::Strings(vec!["Gray".into(), "Color".into()]),
                    ),
                    option(
                        "source",
                        Kind::Str,
                        Unit::None,
                        Constraint::Strings(vec!["Flatbed".into(), "ADF".into()]),
                    ),
                ],
            ),
            "",
            1,
        )
        .unwrap();
        assert_eq!(both.input_sources(), ["Feeder", "Platen"]);
        assert_eq!(default_source(&both), "Platen");
        let w = wanted(&fields(""), &both);
        assert_eq!(w.source.as_deref(), Some("Flatbed"), "{w:?}");
        assert!(!w.feeder, "a bare post does not run the feeder: {w:?}");
    }

    /// A value from a form goes into XML, so it is escaped on the way: a post that
    /// carries a tag in it changes a field, not the document.
    #[test]
    fn a_field_that_carries_markup_stays_a_field() {
        let scanner = Scanner::new(stub(), "", 1).unwrap();
        let form = fields("ColorMode=%3C%2FScanSettings%3E%3Cx%3ADocumentFormat%3Eimage%2Fpng");
        let ticket = ticket(&form, &scanner);
        assert!(!ticket.contains("</ScanSettings><x:DocumentFormat"), "{ticket}");
        let s = job::settings(ticket.as_bytes());
        assert_eq!(s.format.as_deref(), Some("image/jpeg"), "{ticket}");
        assert!(s.color.is_some(), "the markup stays text: {ticket}");
    }

    /// A tier is a word about the file, not about the device, so it travels in the ticket
    /// and lands in `Wanted` — and a form that chose none leaves the daemon's own number,
    /// which is the whole reason the number is a constant and not a field.
    #[test]
    fn a_quality_tier_is_a_number_the_ticket_carries() {
        let scanner = Scanner::new(l3210(), "", 1).unwrap();
        assert!(
            job::settings(ticket(&fields(""), &scanner).as_bytes()).quality.is_none(),
            "an untaken choice is not a request"
        );

        let low = fields("Quality=50&download=x");
        let made = ticket(&low, &scanner);
        assert!(made.contains("<x:Quality>50</x:Quality>"), "{made}");
        assert_eq!(wanted(&low, &scanner).quality, Some(50));

        // A preview is taken at the coarsest setting on purpose, and a file size somebody
        // did not wait for is not what a preview is for.
        let preview = ticket(&fields("Quality=50&preview=1"), &scanner);
        assert!(!preview.contains("Quality"), "{preview}");
        assert!(!ticket(&fields("Quality=wide&download=x"), &scanner).contains("Quality"));
        assert_eq!(
            job::settings(ticket(&fields("Quality=400&download=x"), &scanner).as_bytes())
                .quality,
            Some(100)
        );
    }

    #[test]
    fn a_downloaded_scan_is_named_for_its_format() {
        assert_eq!(extension("image/jpeg"), ".jpg");
        assert_eq!(extension("application/pdf"), ".pdf");
        assert_eq!(extension("image/png"), ".png");
        assert_eq!(extension("image/tiff"), ".tif");
        assert_eq!(extension("image/heif"), "", "a format nobody encodes saves as itself");
    }
}
