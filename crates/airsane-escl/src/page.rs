//! The administrative HTML pages, and the scan form that replaces scanservjs.
//!
//! Upstream ships a JavaScript app for this; what a browser actually needs from a
//! daemon on a 900 MB box is a form and two buttons. The markup lives in
//! `templates/` and the skin in `assets/scan.css`, both compiled into the binary —
//! `page.rs` decides *what* there is to say and the template says it. Nothing is
//! fetched by a script: the form posts to the same endpoint an eSCL client uses,
//! through `crate::form`, which turns the choice into a `ScanSettings` ticket, so
//! there is one path from a dropdown to a scan rather than two that can disagree.
//!
//! Escaping is askama's, on by default for `.html`, so a value that came from a
//! device or from a post cannot end an attribute or open a tag. The only raw
//! interpolation in either template is our own stylesheet.

use crate::form::{self, Form};
use crate::i18n::{Lang, KEY};
use crate::job;
use crate::scanner::{Scanner, MIME_JPEG, MIME_PDF};
use askama::Template;

/// The whole skin, inlined into the page. A file rather than a string in this module
/// so it can be opened in an editor and read as CSS.
const CSS: &str = include_str!("../assets/scan.css");

/// The query that carries this page's language into the next request. Every link the page
/// draws takes it, because a person who chose 中文 must not lose it on the next click. The
/// two documents a client reads do not take it: they are XML, and their words are not ours.
fn tail(lang: Lang) -> String {
    format!("{KEY}={}", lang.code())
}

/// One scanner on the index page, with the three places a client goes from there.
struct Entry {
    root: String,
    make_and_model: String,
    device_name: String,
    capabilities: String,
    status: String,
}

#[derive(Template)]
#[template(path = "index.html")]
struct IndexPage {
    css: &'static str,
    lang: Lang,
    lang_href: String,
    lang_label: &'static str,
    scanners: Vec<Entry>,
}

pub struct ScannerLinks {
    pub make_and_model: String,
    pub device_name: String,
    /// Where this scanner is mounted, from its own `Scanner::path`. The list has to
    /// take it per entry rather than derive one root from the base path: the base is
    /// only the first half, so the links it produced pointed above the scanner and
    /// every one of them answered 404 while the scan page's own links worked.
    pub path: String,
}

/// One line per scanner, linking to the documents a client would fetch.
pub fn main_page(scanners: &[ScannerLinks], lang: Lang) -> String {
    let page = IndexPage {
        css: CSS,
        lang,
        lang_href: format!("/?{}", tail(lang.other())),
        lang_label: lang.other().label(),
        scanners: scanners
            .iter()
            .map(|scanner| {
                let root = format!("{}/", scanner.path);
                Entry {
                    root: format!("{root}?{}", tail(lang)),
                    make_and_model: scanner.make_and_model.clone(),
                    device_name: scanner.device_name.clone(),
                    capabilities: format!("{root}ScannerCapabilities"),
                    status: format!("{root}ScannerStatus"),
                }
            })
            .collect(),
    };
    render(&page)
}

/// What the page shows: the device, the choices the last post left standing, and
/// whatever that post had to say.
///
/// `preview` is the URI of the image the last preview produced, and `note` is a line
/// for the person rather than an error code — a busy device or a value the backend
/// refused is otherwise invisible until the scan comes out wrong. `busy` is the device
/// saying it is already scanning, which is the one case where the page can offer a way
/// out of the wait.
pub struct View<'a> {
    pub scanner: &'a Scanner,
    pub chosen: &'a Form,
    pub note: Option<&'a str>,
    pub preview: Option<&'a str>,
    pub busy: bool,
    /// Which of the two tables the page answers from, decided by `Lang::negotiate` from the
    /// request's own `?lang=` or `Accept-Language`.
    pub lang: Lang,
    /// Every scanner served, this one included. The page turns it into the links that
    /// switch devices, which is the only way a person on `/eSCL` reaches the next one:
    /// a second scanner lives under its own UUID, which nobody types.
    pub scanners: &'a [ScannerLinks],
}

/// One dropdown, with the entry the last post chose marked on it.
struct Row {
    label: String,
    name: &'static str,
    choices: Vec<Choice>,
}

struct Choice {
    value: String,
    /// What the entry reads as. For a device's own values this is the value itself, and
    /// for ours — the quality tiers — it is the word for it in the page's language.
    text: String,
    selected: bool,
    /// Whether this device lists it. A request for something the device does not
    /// offer stays visible rather than being quietly replaced.
    offered: bool,
}

/// One of the four area boxes, already holding the window that would be scanned.
///
/// A box carries the number the last post earned rather than the number it was sent: a
/// width of 400 typed on a 216 mm glass comes back as 216, because the clamp is the answer
/// and a page that repeats the question is a page that lies about what it will do.
struct Number {
    label: String,
    name: &'static str,
    value: String,
    min: String,
    max: String,
}

/// A scanner other than the one the page belongs to.
struct Other {
    label: String,
    href: String,
}

#[derive(Template)]
#[template(path = "scan.html")]
struct ScanPage<'a> {
    css: &'static str,
    lang: Lang,
    lang_href: String,
    lang_label: &'static str,
    title: &'a str,
    action: String,
    capabilities: String,
    status: String,
    rows: Vec<Row>,
    numbers: Vec<Number>,
    presets: Vec<String>,
    /// The current window as a shape: `aspect-ratio` for the frame, and the same two
    /// numbers in millimetres for the word inside it.
    frame: String,
    frame_label: String,
    note: &'a str,
    warned: bool,
    preview: Option<&'a str>,
    busy: bool,
    device: &'a str,
    uuid: String,
    others: Vec<Other>,
}

/// The scan page for one device: five choices, the buttons, and the last preview.
pub fn scanner_page(view: &View) -> String {
    let scanner = view.scanner;
    let lang = view.lang;
    let path = scanner.path();
    let note = note(view);
    let (aspect, shape) = frame_shape(scanner, view.chosen);
    let page = ScanPage {
        css: CSS,
        lang,
        lang_href: format!("{path}/?{}", tail(lang.other())),
        lang_label: lang.other().label(),
        title: scanner.make_and_model(),
        action: format!("{path}?{}", tail(lang)),
        capabilities: format!("{path}/ScannerCapabilities"),
        status: format!("{path}/ScannerStatus"),
        rows: rows(scanner, view.chosen, lang),
        numbers: numbers(scanner, view.chosen, lang),
        presets: presets(scanner),
        frame: aspect,
        frame_label: shape,
        note: note.as_deref().unwrap_or_default(),
        warned: note.is_some(),
        preview: view.preview,
        busy: view.busy,
        device: scanner.device_name(),
        uuid: scanner.uuid(),
        others: view
            .scanners
            .iter()
            // By mount point, not by name: two scanners of one model report the same
            // `device_name` and the same `make_and_model`, and a filter on either of
            // those drops the sibling along with the page itself, leaving a switcher
            // that never appears. `set_uri` makes every path unique.
            .filter(|other| other.path != path)
            .map(|other| Other {
                label: other.make_and_model.clone(),
                href: format!("{}/?{}", other.path, tail(lang)),
            })
            .collect(),
    };
    render(&page)
}

/// The selects and the area boxes, each offering only what this device can do, each
/// showing the entry the last post left standing.
///
/// The defaults are `form`'s, which is what a ticket says when the field is missing —
/// so the entry shown is the entry sent.
///
/// `PaperSize` is the one choice upstream's page has that is not a select here: a paper is
/// not a setting a device is asked for, it is a way to write four numbers, so it is drawn
/// as the buttons below them.
fn rows(scanner: &Scanner, chosen: &Form, lang: Lang) -> Vec<Row> {
    let resolutions: Vec<String> = scanner
        .form_resolutions()
        .iter()
        .map(|res| format!("{res:.0} dpi"))
        .collect();
    let resolution_default = format!("{} dpi", form::default_resolution(scanner));

    let mut rows = Vec::new();
    for (label, name, choices, wanted) in [
        (
            "ui.format",
            "DocumentFormat",
            scanner.document_formats().to_vec(),
            MIME_JPEG,
        ),
        (
            "ui.colour",
            "ColorMode",
            scanner.color_modes().to_vec(),
            form::default_color(scanner),
        ),
        (
            "ui.feeding",
            "InputSource",
            scanner.input_sources().to_vec(),
            form::default_source(scanner),
        ),
        (
            "ui.resolution",
            "Resolution",
            resolutions,
            resolution_default.as_str(),
        ),
    ] {
        let wanted = chosen
            .value(name)
            .filter(|value| !value.is_empty())
            .unwrap_or(wanted);
        let mut row = Row {
            label: lang.t(label),
            name,
            choices: choices
                .iter()
                .map(|value| Choice {
                    value: value.clone(),
                    text: value_text(name, value, lang),
                    selected: value == wanted,
                    offered: true,
                })
                .collect(),
        };
        if !wanted.is_empty() && !choices.iter().any(|value| value == wanted) {
            // `job::want` snaps this to something the device does offer, and a page
            // that hides that is a page nobody trusts.
            row.choices.push(Choice {
                value: wanted.to_string(),
                text: value_text(name, wanted, lang),
                selected: true,
                offered: false,
            });
        }
        rows.push(row);
    }
    // The tiers, in their own order, with the word for the tier shown and the number sent.
    let quality = form::quality(chosen)
        .unwrap_or_else(form::default_quality)
        .to_string();
    rows.push(Row {
        label: lang.t("ui.quality"),
        name: "Quality",
        choices: form::QUALITY_TIERS
            .iter()
            .map(|(key, tier)| Choice {
                value: tier.to_string(),
                text: lang.t(key),
                selected: *tier.to_string() == quality,
                offered: true,
            })
            .collect(),
    });
    rows
}

/// What a row shows for a value the device sent.
///
/// Only the label. `Choice.value` stays the device's own string, so the ticket posts exactly
/// what the capability document listed — the one thing a friendlier label must not cost.
/// An unmapped value passes through: guessing at a mode nobody has seen is how a page ends up
/// describing a device it did not hear from.
fn value_text(field: &str, value: &str, lang: Lang) -> String {
    match (field, value) {
        // Format names are not English words, so they need no second table.
        ("DocumentFormat", "image/jpeg") => "JPEG".to_string(),
        ("DocumentFormat", "image/png") => "PNG".to_string(),
        ("DocumentFormat", "application/pdf") => "PDF".to_string(),
        ("DocumentFormat", "image/tiff") => "TIFF".to_string(),
        ("ColorMode", value) => {
            let mode = value.to_ascii_lowercase();
            // `RGB24` and `Colour` are the same ask from two different backends, and epsonds
            // says `Grayscale8` where another backend says `Gray`.
            if mode.contains("rgb") || mode.contains("color") || mode.contains("colour") {
                lang.t("ui.colour_color")
            } else if mode.contains("gray") || mode.contains("grey") {
                lang.t("ui.colour_gray")
            } else if mode.contains("mono") || mode.contains("lineart") || mode.contains("binary")
            {
                lang.t("ui.colour_mono")
            } else {
                value.to_string()
            }
        }
        ("InputSource", value) => {
            let source = value.to_ascii_lowercase();
            if source.contains("platen") || source.contains("flatbed") || source.contains("flat") {
                lang.t("ui.source_platen")
            } else if source.contains("feeder") || source.contains("adf") {
                lang.t("ui.source_feeder")
            } else {
                value.to_string()
            }
        }
        _ => value.to_string(),
    }
}

/// The four boxes, holding the window this form asks for.
fn numbers(scanner: &Scanner, chosen: &Form, lang: Lang) -> Vec<Number> {
    let glass = form::glass_mm(scanner);
    let area = form::window(chosen, scanner);
    [
        ("Top", "ui.top", area.top, 0.0, glass.1),
        ("Left", "ui.left", area.left, 0.0, glass.0),
        (
            "Width",
            "ui.width",
            area.width,
            form::MIN_MM,
            glass.0,
        ),
        (
            "Height",
            "ui.height",
            area.height,
            form::MIN_MM,
            glass.1,
        ),
    ]
    .iter()
    .map(|(name, key, value, min, max)| Number {
        label: lang.t(key),
        name,
        value: format!("{value:.1}"),
        min: format!("{min:.1}"),
        max: format!("{max:.1}"),
    })
    .collect()
}

/// The paper buttons. A name is a size and not a sentence, so these are the same words in
/// either language — which is also what makes them match the name a ticket carries.
fn presets(scanner: &Scanner) -> Vec<String> {
    form::papers(scanner)
        .iter()
        .map(|paper| paper.to_string())
        .collect()
}

/// The empty preview: the window the boxes hold, drawn to scale.
///
/// The first string is an `aspect-ratio`, the second the same rectangle said in
/// millimetres. Both come from the clamped window rather than from what was typed, so the
/// shape on the page is the shape the lamp will be pointed at — which is the one thing a
/// number in a box cannot show on its own.
fn frame_shape(scanner: &Scanner, chosen: &Form) -> (String, String) {
    let area = form::window(chosen, scanner);
    (
        format!("{:.3} / {:.3}", area.width, area.height),
        format!("{:.1} × {:.1} mm", area.width, area.height),
    )
}

/// The line under the buttons: what the last post said, or the one thing worth
/// warning about before a person presses it.
fn note(view: &View) -> Option<String> {
    if let Some(note) = view.note {
        return Some(note.to_string());
    }
    let scanner = view.scanner;
    let lang = view.lang;
    let source = view
        .chosen
        .or("InputSource", form::default_source(scanner));
    let format = view.chosen.or("DocumentFormat", MIME_JPEG);
    if job::is_feeder(source) && format == MIME_PDF {
        return Some(lang.t("note.feeder_pdf"));
    }
    if job::is_feeder(source) && !scanner.has_adf() {
        return Some(lang.t("note.no_adf"));
    }
    None
}

/// A template writing into a `String` cannot fail; a daemon that answers with an
/// empty page on the off chance it does is still better than one that stops.
fn render<T: Template>(page: &T) -> String {
    page.render().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::fixture::{l3210, stub};

    /// A scanner as the server hands one to the page: the first one, so it answers at
    /// the compatible path `/eSCL`.
    fn scanner(model: crate::scanner::Model) -> Scanner {
        let mut scanner = Scanner::new(model, "", 1).unwrap();
        scanner.set_uri(0);
        scanner
    }

    fn page(model: crate::scanner::Model) -> String {
        let scanner = scanner(model);
        let form = Form::default();
        scanner_page(&View {
            scanner: &scanner,
            chosen: &form,
            note: None,
            preview: None,
            busy: false,
            scanners: &[],
            lang: Lang::En,
        })
    }

    #[test]
    fn the_index_links_the_scanner_endpoints() {
        let links = vec![ScannerLinks {
            make_and_model: "EPSON L3210 Series".into(),
            device_name: "epsonscan2:L3210".into(),
            path: "/eSCL".into(),
        }];
        let html = main_page(&links, Lang::En);
        assert!(html.contains("href=\"/eSCL/?lang=en\""), "{html}");
        assert!(html.contains("href=\"/eSCL/ScannerCapabilities\""), "{html}");
        assert!(html.contains("href=\"/eSCL/ScannerStatus\""), "{html}");
        assert!(html.contains("EPSON L3210 Series"));
    }

    /// The base path is not the scanner's path, and the two differ by the mount point.
    /// A list that derived its links from the base used to answer 404 on every link it
    /// printed, which is the bug this pins.
    #[test]
    fn the_links_follow_each_scanner_not_the_base_path() {
        let links = vec![
            ScannerLinks {
                make_and_model: "First".into(),
                device_name: "a:dev".into(),
                path: "/eSCL".into(),
            },
            ScannerLinks {
                make_and_model: "Second".into(),
                device_name: "b:dev".into(),
                path: "/eSCL2".into(),
            },
        ];
        let html = main_page(&links, Lang::En);
        assert!(html.contains("/eSCL/ScannerCapabilities"), "{html}");
        assert!(html.contains("/eSCL2/ScannerCapabilities"), "{html}");
    }

    #[test]
    fn an_empty_index_says_so_rather_than_showing_nothing() {
        assert!(main_page(&[], Lang::En).contains("No scanners found"));
    }

    /// A second scanner answers under its own UUID, which nobody types, so the page has
    /// to name it. With one device the sentence is absent: it would say nothing.
    #[test]
    fn the_page_links_the_other_scanners_by_name() {
        let dev = scanner(l3210());
        let form = Form::default();
        let links = vec![
            ScannerLinks {
                make_and_model: dev.make_and_model().to_string(),
                device_name: dev.device_name().to_string(),
                path: dev.path(),
            },
            ScannerLinks {
                make_and_model: "EPSON XP-2100 Series".into(),
                device_name: "epsonscan2:XP-2100 Series:003:009".into(),
                path: "/7127c486-0000-0000-0000-000000000002".into(),
            },
        ];
        let html = scanner_page(&View {
            scanner: &dev,
            chosen: &form,
            note: None,
            preview: None,
            busy: false,
            scanners: &links,
            lang: Lang::En,
        });
        assert!(html.contains("Switch to:"), "{html}");
        assert!(html.contains("EPSON XP-2100 Series"), "{html}");
        assert!(
            html.contains("href=\"/7127c486-0000-0000-0000-000000000002/?lang=en\""),
            "{html}"
        );
        assert!(
            !html.contains("href=\"/eSCL/?lang=en\""),
            "the page does not offer to switch to itself: {html}"
        );
        assert!(!page(l3210()).contains("Switch to"), "one scanner, no switcher");
    }

    #[test]
    fn model_names_are_escaped() {
        let links = vec![ScannerLinks {
            make_and_model: "<script>alert(1)</script>".into(),
            device_name: "x".into(),
            path: "/eSCL".into(),
        }];
        assert!(!main_page(&links, Lang::En).contains("<script>"));
    }

    /// The page is the whole scan UI, so the parts a client needs are the parts that
    /// have to be there: it posts to itself, urlencoded, and every field upstream's
    /// page names.
    #[test]
    fn the_page_is_a_form_that_posts_to_the_scanner_itself() {
        let html = page(l3210());
        assert!(
            html.contains("<form id=\"scan\" class=\"settings\" method=\"post\" action=\"/eSCL?lang=en\""),
            "{html}"
        );
        assert!(html.contains("application/x-www-form-urlencoded"), "{html}");
        // The area lives in the column beside the picture, outside the `<form>` element, and
        // posts with it because HTML5 lets a control name the form it belongs to. Without
        // these two the numbers are decoration, and a page that sends a ticket that ignores
        // its own boxes is worse than a page with no boxes.
        assert!(
            html.contains("name=\"Width\" value=\"210.0\" min=\"1.0\" max=\"215.9\" step=\"0.1\" inputmode=\"decimal\" form=\"scan\""),
            "{html}"
        );
        assert!(
            html.contains("name=\"paper\" value=\"A4 Portrait\" form=\"scan\""),
            "{html}"
        );
        for name in [
            "DocumentFormat",
            "ColorMode",
            "InputSource",
            "Resolution",
            "Quality",
            "Left",
            "Top",
            "Width",
            "Height",
            "paper",
        ] {
            assert!(html.contains(&format!("name=\"{name}\"")), "{name}: {html}");
        }
        for button in ["download", "preview", "clear"] {
            assert!(html.contains(&format!("name=\"{button}\"")), "{button}: {html}");
        }
        // A page nobody has touched yet is not empty: it stands at the largest paper the
        // glass holds, and says so in the boxes.
        assert!(html.contains("name=\"Width\" value=\"210.0\""), "{html}");
        assert!(html.contains("/ScannerCapabilities"), "{html}");
        assert!(html.contains("epsonscan2:"), "{html}");
        // Before anything has been scanned the middle column is not blank: it is the window
        // the boxes hold, drawn to its own ratio, so a strip across the glass reads as one.
        assert!(
            html.contains("class=\"frame\" style=\"aspect-ratio:"),
            "{html}"
        );
        assert!(html.contains("210.0 × 297.0 mm"), "{html}");
        // The boxes are in the screenshot's order — where on the glass first, then how much
        // of it — because four numbers in a column are read top-down, not in table order.
        let top = html.find(">Top (mm)<").expect("the top margin box");
        let left = html.find(">Left (mm)<").expect("the left margin box");
        let width = html.find(">Width (mm)<").expect("the width box");
        let height = html.find(">Height (mm)<").expect("the height box");
        assert!(top < left && left < width && width < height, "{html}");
    }

    /// A dropdown only offers what this device can do, and it says which one is
    /// showing. The L3210 has no feeder and no A3, so neither appears; 50 dpi is the
    /// coarsest it reaches, so that is the first entry.
    ///
    /// The paper names are not in a dropdown: a paper fills the four area boxes, so it is
    /// drawn as a button beside them, and the glass decides which ones appear.
    #[test]
    fn the_choices_come_from_the_device() {
        let html = page(l3210());
        assert!(html.contains("<option value=\"Platen\" selected>"), "{html}");
        assert!(!html.contains(">Feeder<"), "{html}");
        assert!(!html.contains("A4 Landscape"), "{html}");
        assert!(html.contains("<option value=\"50 dpi\">"), "{html}");
        assert!(html.contains("<option value=\"300 dpi\" selected>"), "{html}");
        assert!(html.contains("name=\"paper\" value=\"A4 Portrait\""), "{html}");
        assert!(html.contains("name=\"paper\" value=\"Full\""), "{html}");
        assert!(html.contains("<option value=\"image/jpeg\" selected>"), "{html}");
    }

    /// The row says what a mode is for, the ticket says what the device called it.
    ///
    /// `Grayscale8` is not a choice a person makes; it is an enum member that reached the
    /// capability document. Showing it costs the page the comparison scanservjs's users
    /// actually make — colour, gray, or line art — so the label is ours and the value stays
    /// the device's, which is the split `Choice` was already built for.
    #[test]
    fn a_device_value_is_said_in_words_but_sent_in_its_own() {
        let html = page(l3210());
        assert!(
            html.contains("<option value=\"RGB24\">Color</option>"),
            "{html}"
        );
        assert!(
            html.contains("<option value=\"Grayscale8\" selected>Grayscale</option>"),
            "{html}"
        );
        assert!(
            html.contains("<option value=\"image/jpeg\" selected>JPEG</option>"),
            "{html}"
        );
        assert!(
            html.contains("<option value=\"Platen\" selected>Flatbed</option>"),
            "{html}"
        );
        // The field names are still the eSCL ones, and a Chinese page says the same words in
        // Chinese while posting the same values.
        assert!(html.contains("name=\"ColorMode\""), "{html}");
        let zh = {
            let scanner = scanner(l3210());
            scanner_page(&View {
                scanner: &scanner,
                chosen: &Form::default(),
                note: None,
                preview: None,
                busy: false,
                scanners: &[],
                lang: Lang::Zh,
            })
        };
        assert!(zh.contains("<option value=\"RGB24\">彩色</option>"), "{zh}");
        assert!(
            zh.contains("<option value=\"Grayscale8\" selected>灰度</option>"),
            "{zh}"
        );
        assert!(zh.contains("<option value=\"Platen\" selected>稿台玻璃</option>"), "{zh}");
    }

    /// A value nobody has seen is passed through, not guessed at.
    #[test]
    fn an_unlisted_device_value_stays_the_devices() {
        assert_eq!(value_text("ColorMode", "CMYK", Lang::En), "CMYK");
        assert_eq!(value_text("InputSource", "RearTray", Lang::En), "RearTray");
        assert_eq!(value_text("DocumentFormat", "image/tiff", Lang::En), "TIFF");
        assert_eq!(
            value_text("DocumentFormat", "image/heif", Lang::En),
            "image/heif",
            "a format this page has no word for stays the string the device sent"
        );
        // The resolution rows already read as numbers with a unit, so they are left alone.
        assert_eq!(value_text("Resolution", "600 dpi", Lang::En), "600 dpi");
    }

    /// The area the page shows is the area the ticket carries, in millimetres, and a
    /// number that cannot fit the glass comes back bounded. A page that repeated the
    /// impossible figure instead of the one it used would be the one place a wrong scan
    /// could hide.
    #[test]
    fn the_area_boxes_hold_the_window_that_will_be_scanned() {
        let scanner = scanner(l3210());
        let glass = form::glass_mm(&scanner);

        let typed = Form::parse(b"Left=10&Top=20&Width=100&Height=150&download=x");
        let html = scanner_page(&View {
            scanner: &scanner,
            chosen: &typed,
            note: None,
            preview: None,
            busy: false,
            scanners: &[],
            lang: Lang::En,
        });
        for (name, value) in [
            ("Left", "10.0"),
            ("Top", "20.0"),
            ("Width", "100.0"),
            ("Height", "150.0"),
        ] {
            assert!(html.contains(&format!("name=\"{name}\" value=\"{value}\"")), "{name}: {html}");
        }
        // Ten millimetres is 118 dots at the ticket's reference resolution, and a page
        // off by 25.4 here is a scan with the wrong margin on it.
        let ticket = form::ticket(&typed, &scanner);
        assert!(ticket.contains("<x:XOffset>118</x:XOffset>"), "{ticket}");
        assert!(ticket.contains("<x:YOffset>236</x:YOffset>"), "{ticket}");
        assert!(ticket.contains("<x:Width>1181</x:Width>"), "{ticket}");
        assert!(ticket.contains("<x:Height>1772</x:Height>"), "{ticket}");

        let over = Form::parse(b"Width=400&Height=900&download=x");
        let html = scanner_page(&View {
            scanner: &scanner,
            chosen: &over,
            note: None,
            preview: None,
            busy: false,
            scanners: &[],
            lang: Lang::En,
        });
        assert!(
            html.contains(&format!(
                "name=\"Width\" value=\"{:.1}\"",
                glass.0
            )),
            "a width past the edge is shortened to it: {html}"
        );
        assert!(
            html.contains(&format!("name=\"Height\" value=\"{:.1}\"", glass.1)),
            "{html}"
        );

        // A margin so far right that hardly any glass is left beside it keeps the margin
        // and loses the width: moving what somebody typed is the one thing not to do.
        let edge = Form::parse(b"Left=900&download=x");
        let html = scanner_page(&View {
            scanner: &scanner,
            chosen: &edge,
            note: None,
            preview: None,
            busy: false,
            scanners: &[],
            lang: Lang::En,
        });
        assert!(html.contains(&format!("name=\"Left\" value=\"{:.1}\"", glass.0 - 1.0)), "{html}");
        assert!(html.contains("name=\"Width\" value=\"1.0\""), "{html}");
    }

    /// A pressed paper writes the boxes and the numbers that were in them go with it: the
    /// button is the thing that was touched, and a stale box left behind would be scanned
    /// instead of the paper somebody just chose.
    #[test]
    fn a_pressed_paper_overrules_the_boxes_it_refills() {
        let scanner = scanner(l3210());
        let pressed = Form::parse(b"paper=A5+Portrait&Width=210&Height=297&download=x");
        let area = form::window(&pressed, &scanner);
        assert!(area.left.abs() < 0.01 && area.top.abs() < 0.01, "{area:?}");
        assert!((area.width - 148.0).abs() < 0.1, "{area:?}");
        assert!((area.height - 210.0).abs() < 0.1, "{area:?}");

        // Without a button the boxes are the answer, whatever paper they were filled from.
        let typed = Form::parse(b"Width=100&Height=50&PaperSize=A4+Portrait&download=x");
        let area = form::window(&typed, &scanner);
        assert!((area.width - 100.0).abs() < 0.01, "{area:?}");
        assert!((area.height - 50.0).abs() < 0.01, "{area:?}");
    }

    /// A posted choice is the one shown again, so the page after a scan still says
    /// what the next scan will do. A value the device does not offer stays visible with
    /// the word on it rather than being replaced.
    #[test]
    fn a_posted_choice_is_the_one_shown_back() {
        let scanner = scanner(l3210());
        let posted = Form::parse(
            b"DocumentFormat=application%2Fpdf&Resolution=600+dpi&preview=Update+preview",
        );
        let html = scanner_page(&View {
            scanner: &scanner,
            chosen: &posted,
            note: Some("The scanner is busy with another job."),
            preview: Some("/eSCL/eSCL/ScanJobs/6f1c/NextDocument"),
            busy: false,
            scanners: &[],
            lang: Lang::En,
        });
        assert!(html.contains("<option value=\"600 dpi\" selected>"), "{html}");
        assert!(html.contains("Scan and download"), "{html}");
        assert!(
            html.contains("<img src=\"/eSCL/eSCL/ScanJobs/6f1c/NextDocument\""),
            "{html}"
        );
        assert!(html.contains("scanner is busy"), "{html}");
        assert!(html.contains("<option value=\"Platen\" selected>"), "{html}");
    }

    /// Nothing may reach the page unescaped, in either direction: a device name with
    /// markup in it and a posted value with a quote in it are both somebody else's
    /// string. The entity spelling is askama's rather than the XML writer's, so what is
    /// pinned here is the promise: no tag opens, and the value stays inside its
    /// attribute.
    #[test]
    fn neither_a_device_name_nor_a_posted_value_ends_a_tag() {
        let scanner = scanner(l3210());
        let posted = Form::parse(b"Resolution=%22%3E%3Cscript%3E&PaperSize=A4+Portrait");
        let html = scanner_page(&View {
            scanner: &scanner,
            chosen: &posted,
            note: None,
            preview: None,
            busy: false,
            scanners: &[],
            lang: Lang::En,
        });
        assert!(!html.contains("<script>"), "{html}");
        assert!(
            html.contains("value=\"&#34;&#62;&#60;script&#62;\""),
            "the posted value escaped its attribute: {html}"
        );
    }

    /// A feeder asking for a PDF is the one case where the result is not what the
    /// words promise, so it says so before the button is pressed rather than after.
    #[test]
    fn a_feeder_and_a_pdf_are_warned_about() {
        let html = page(stub());
        assert!(!html.contains("one PDF per page"), "{html}");

        let scanner = scanner(l3210());
        let posted = Form::parse(b"InputSource=Feeder&DocumentFormat=application%2Fpdf");
        let html = scanner_page(&View {
            scanner: &scanner,
            chosen: &posted,
            note: None,
            preview: None,
            busy: false,
            scanners: &[],
            lang: Lang::En,
        });
        assert!(html.contains("one PDF per page"), "{html}");
    }

    /// A scan holds the device for as long as it takes — eighteen seconds at 300 dpi on
    /// this glass — so the page that reports the wait has to be the page that can end
    /// it. The button is only drawn while something is in flight, because a Stop that
    /// does nothing is a button that lies.
    #[test]
    fn a_scan_in_flight_can_be_stopped_from_the_page() {
        let scanner = scanner(l3210());
        let form = Form::default();
        let idle = scanner_page(&View {
            scanner: &scanner,
            chosen: &form,
            note: None,
            preview: None,
            busy: false,
            scanners: &[],
            lang: Lang::En,
        });
        assert!(!idle.contains("name=\"cancel\""), "{idle}");

        let busy = scanner_page(&View {
            scanner: &scanner,
            chosen: &form,
            note: Some("The scanner is busy with another job. Wait for it, or stop it below."),
            preview: None,
            busy: true,
            scanners: &[],
            lang: Lang::En,
        });
        assert!(busy.contains("name=\"cancel\""), "{busy}");
        assert!(busy.contains("Stop and free the scanner"), "{busy}");
        assert!(busy.contains("busy with another job"), "{busy}");
    }

    /// The switcher's whole promise: one device, one ticket, two languages. What must not
    /// come across is the eSCL vocabulary — a select whose value read 图片格式 would post a
    /// ticket no backend recognises, which is the one thing a translation may not cost.
    #[test]
    fn the_page_answers_in_the_language_it_was_asked_for() {
        let scanner = scanner(l3210());
        let form = Form::default();
        let links = vec![ScannerLinks {
            make_and_model: "EPSON XP-2100 Series".into(),
            device_name: "epsonscan2:XP-2100 Series:003:009".into(),
            path: "/7127c486-0000-0000-0000-000000000002".into(),
        }];
        let zh = scanner_page(&View {
            scanner: &scanner,
            chosen: &form,
            note: None,
            preview: None,
            busy: true,
            scanners: &links,
            lang: Lang::Zh,
        });
        assert!(zh.contains("<html lang=\"zh-CN\">"), "{zh}");
        assert!(zh.contains("value=\"扫描并下载\""), "{zh}");
        assert!(zh.contains("value=\"停止并释放扫描仪\""), "{zh}");
        assert!(zh.contains("切换到："), "{zh}");
        assert!(zh.contains(">分辨率<"), "{zh}");
        assert!(zh.contains(">扫描区域<"), "{zh}");
        assert!(zh.contains(">上边距 (mm)<"), "{zh}");
        assert!(zh.contains(">质量<"), "{zh}");
        assert!(zh.contains(">低</option>"), "the tiers are words: {zh}");
        // A paper name is a size and not a sentence, so the buttons keep the name the
        // ticket carries. The millimetres beside them are ours, and are not translated
        // either: `mm` is the unit, not the word for it.
        assert!(zh.contains("name=\"paper\" value=\"US Letter\""), "{zh}");
        assert!(zh.contains("name=\"Width\" value=\"210.0\""), "{zh}");
        assert!(zh.contains(">English<"), "the switcher names the other table: {zh}");
        // Every link that comes back to us carries the choice, so a click and a post both
        // stay in the language the person picked.
        assert!(zh.contains("action=\"/eSCL?lang=zh-CN\""), "{zh}");
        assert!(
            zh.contains("href=\"/7127c486-0000-0000-0000-000000000002/?lang=zh-CN\""),
            "{zh}"
        );
        assert!(zh.contains("?lang=en\""), "the switcher offers the other one: {zh}");
        // What the device sent stays as the device spelled it.
        assert!(zh.contains("<option value=\"image/jpeg\" selected>"), "{zh}");
        assert!(zh.contains("name=\"Resolution\""), "{zh}");
        assert!(!zh.contains("name=\"分辨率\""), "{zh}");
        assert!(!zh.contains("Scan and download"), "{zh}");

        let index = main_page(&links, Lang::Zh);
        assert!(index.contains(">扫描仪<"), "{index}");
        assert!(!index.contains(">Scanners<"), "{index}");
        assert!(
            index.contains("href=\"/7127c486-0000-0000-0000-000000000002/?lang=zh-CN\""),
            "a chooser click keeps the language: {index}"
        );
        assert!(index.contains("?lang=en\""), "{index}");
    }
}
