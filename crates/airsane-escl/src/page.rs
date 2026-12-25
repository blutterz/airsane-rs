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
use crate::job;
use crate::scanner::{Scanner, MIME_JPEG, MIME_PDF};
use askama::Template;

/// The whole skin, inlined into the page. A file rather than a string in this module
/// so it can be opened in an editor and read as CSS.
const CSS: &str = include_str!("../assets/scan.css");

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
    scanners: Vec<Entry>,
}

pub struct ScannerLinks {
    pub make_and_model: String,
    pub device_name: String,
}

/// One line per scanner, linking to the documents a client would fetch.
pub fn main_page(base: &str, scanners: &[ScannerLinks]) -> String {
    let root = if base.is_empty() {
        String::from("/")
    } else {
        format!("/{}/", base.trim_matches('/'))
    };
    let page = IndexPage {
        css: CSS,
        scanners: scanners
            .iter()
            .map(|scanner| Entry {
                root: root.clone(),
                make_and_model: scanner.make_and_model.clone(),
                device_name: scanner.device_name.clone(),
                capabilities: format!("{root}ScannerCapabilities"),
                status: format!("{root}ScannerStatus"),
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
}

/// One dropdown, with the entry the last post chose marked on it.
struct Row {
    label: &'static str,
    name: &'static str,
    choices: Vec<Choice>,
}

struct Choice {
    value: String,
    selected: bool,
    /// Whether this device lists it. A request for something the device does not
    /// offer stays visible rather than being quietly replaced.
    offered: bool,
}

#[derive(Template)]
#[template(path = "scan.html")]
struct ScanPage<'a> {
    css: &'static str,
    title: &'a str,
    action: &'a str,
    capabilities: String,
    status: String,
    rows: Vec<Row>,
    note: &'a str,
    warned: bool,
    preview: Option<&'a str>,
    busy: bool,
    device: &'a str,
    uuid: String,
}

/// The scan page for one device: five choices, the buttons, and the last preview.
pub fn scanner_page(view: &View) -> String {
    let scanner = view.scanner;
    let path = scanner.path();
    let note = note(view);
    let page = ScanPage {
        css: CSS,
        title: scanner.make_and_model(),
        action: &path,
        capabilities: format!("{path}/ScannerCapabilities"),
        status: format!("{path}/ScannerStatus"),
        rows: rows(scanner, view.chosen),
        note: note.as_deref().unwrap_or_default(),
        warned: note.is_some(),
        preview: view.preview,
        busy: view.busy,
        device: scanner.device_name(),
        uuid: scanner.uuid(),
    };
    render(&page)
}

/// The five selects, each offering only what this device can do, each showing the
/// entry the last post left standing.
///
/// The defaults are `form`'s, which is what a ticket says when the field is missing —
/// so the entry shown is the entry sent.
fn rows(scanner: &Scanner, chosen: &Form) -> Vec<Row> {
    let resolutions: Vec<String> = scanner
        .form_resolutions()
        .iter()
        .map(|res| format!("{res:.0} dpi"))
        .collect();
    let resolution_default = format!("{} dpi", form::default_resolution(scanner));
    let papers: Vec<String> = form::papers(scanner)
        .iter()
        .map(|paper| paper.to_string())
        .collect();

    let mut rows = Vec::new();
    for (label, name, choices, wanted) in [
        (
            "Format",
            "DocumentFormat",
            scanner.document_formats().to_vec(),
            MIME_JPEG,
        ),
        (
            "Colour",
            "ColorMode",
            scanner.color_modes().to_vec(),
            form::default_color(scanner),
        ),
        (
            "Feeding",
            "InputSource",
            scanner.input_sources().to_vec(),
            form::default_source(scanner),
        ),
        ("Paper", "PaperSize", papers, form::default_paper(scanner)),
        (
            "Resolution",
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
            label,
            name,
            choices: choices
                .iter()
                .map(|value| Choice {
                    value: value.clone(),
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
                selected: true,
                offered: false,
            });
        }
        rows.push(row);
    }
    rows
}

/// The line under the buttons: what the last post said, or the one thing worth
/// warning about before a person presses it.
fn note(view: &View) -> Option<String> {
    if let Some(note) = view.note {
        return Some(note.to_string());
    }
    let scanner = view.scanner;
    let source = view
        .chosen
        .or("InputSource", form::default_source(scanner));
    let format = view.chosen.or("DocumentFormat", MIME_JPEG);
    if job::is_feeder(source) && format == MIME_PDF {
        return Some(
            "The feeder scans one PDF per page; pages are not joined into one file yet."
                .to_string(),
        );
    }
    if job::is_feeder(source) && !scanner.has_adf() {
        return Some("This device has no feeder; the scan will use the glass.".to_string());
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
        })
    }

    #[test]
    fn the_index_links_the_scanner_endpoints() {
        let links = vec![ScannerLinks {
            make_and_model: "EPSON L3210 Series".into(),
            device_name: "epsonscan2:L3210".into(),
        }];
        let html = main_page("/eSCL", &links);
        assert!(html.contains("href=\"/eSCL/\""), "{html}");
        assert!(html.contains("ScannerCapabilities"));
        assert!(html.contains("EPSON L3210 Series"));
    }

    #[test]
    fn an_empty_index_says_so_rather_than_showing_nothing() {
        assert!(main_page("", &[]).contains("No scanners found"));
    }

    #[test]
    fn model_names_are_escaped() {
        let links = vec![ScannerLinks {
            make_and_model: "<script>alert(1)</script>".into(),
            device_name: "x".into(),
        }];
        assert!(!main_page("/eSCL", &links).contains("<script>"));
    }

    /// The page is the whole scan UI, so the parts a client needs are the parts that
    /// have to be there: it posts to itself, urlencoded, and every field upstream's
    /// page names.
    #[test]
    fn the_page_is_a_form_that_posts_to_the_scanner_itself() {
        let html = page(l3210());
        assert!(html.contains("<form method=\"post\" action=\"/eSCL\""), "{html}");
        assert!(html.contains("application/x-www-form-urlencoded"), "{html}");
        for name in [
            "DocumentFormat",
            "ColorMode",
            "InputSource",
            "PaperSize",
            "Resolution",
        ] {
            assert!(html.contains(&format!("name=\"{name}\"")), "{name}: {html}");
        }
        for button in ["download", "preview"] {
            assert!(html.contains(&format!("name=\"{button}\"")), "{button}: {html}");
        }
        assert!(html.contains("/ScannerCapabilities"), "{html}");
        assert!(html.contains("epsonscan2:"), "{html}");
    }

    /// A dropdown only offers what this device can do, and it says which one is
    /// showing. The L3210 has no feeder and no A3, so neither appears; 50 dpi is the
    /// coarsest it reaches, so that is the first entry.
    #[test]
    fn the_choices_come_from_the_device() {
        let html = page(l3210());
        assert!(html.contains("<option value=\"Platen\" selected>"), "{html}");
        assert!(!html.contains(">Feeder<"), "{html}");
        assert!(!html.contains("A4 Landscape"), "{html}");
        assert!(html.contains("<option value=\"50 dpi\">"), "{html}");
        assert!(html.contains("<option value=\"300 dpi\" selected>"), "{html}");
        assert!(html.contains("<option value=\"A4 Portrait\" selected>"), "{html}");
        assert!(html.contains("<option value=\"image/jpeg\" selected>"), "{html}");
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
        });
        assert!(!idle.contains("name=\"cancel\""), "{idle}");

        let busy = scanner_page(&View {
            scanner: &scanner,
            chosen: &form,
            note: Some("The scanner is busy with another job. Wait for it, or stop it below."),
            preview: None,
            busy: true,
        });
        assert!(busy.contains("name=\"cancel\""), "{busy}");
        assert!(busy.contains("Stop and free the scanner"), "{busy}");
        assert!(busy.contains("busy with another job"), "{busy}");
    }
}
