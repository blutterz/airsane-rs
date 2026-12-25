//! The administrative HTML pages, and the scan form that replaces scanservjs.
//!
//! Upstream ships a JavaScript app for this; what a browser actually needs from a
//! daemon on a 900 MB box is a form and two buttons. The page posts to the same
//! endpoint an eSCL client uses — through `crate::form`, which turns the choice into
//! a `ScanSettings` ticket — so there is one path from a dropdown to a scan rather
//! than two that can disagree, and no script to fail.
//!
//! Every value that came from a device or from a post is escaped on the way out: the
//! make and model of a scanner is a string the backend chose, not one we control.

use crate::form::{self, Form};
use crate::job;
use crate::scanner::{Scanner, MIME_PDF};
use crate::xml::escape;

/// One line per scanner, linking to the documents a client would fetch.
pub fn main_page(base: &str, scanners: &[ScannerLinks]) -> String {
    let root = if base.is_empty() {
        String::from("/")
    } else {
        format!("/{}/", base.trim_matches('/'))
    };
    let mut out = String::from(
        "<!doctype html>\r\n<html lang=\"en\">\r\n<meta charset=utf-8>\r\n<title>AirSane</title>\r\n\
         <style>body{font:14px/1.6 system-ui,sans-serif;margin:2rem auto;max-width:44rem;padding:0 1rem}\
         h1{font-size:1.3rem}li{margin:.4rem 0}a{color:#06c}</style>\r\n\
         <h1>AirSane</h1>\r\n<ul>\r\n",
    );
    if scanners.is_empty() {
        out.push_str("<li>No scanners found. Check the cable, then reload.</li>\r\n");
    }
    for scanner in scanners {
        out.push_str(&format!(
            "<li><a href=\"{root}\">{}</a> &mdash; <code>{}</code><br>\
             <a href=\"{root}ScannerCapabilities\">Capabilities</a> · \
             <a href=\"{root}ScannerStatus\">Status</a></li>\r\n",
            escape(&scanner.make_and_model),
            escape(&scanner.device_name),
        ));
    }
    out.push_str("</ul>\r\n</html>\r\n");
    out
}

pub struct ScannerLinks {
    pub make_and_model: String,
    pub device_name: String,
}

/// What the page shows: the device, the choices the last post left standing, and
/// whatever that post had to say.
///
/// `preview` is the URI of the image the last preview produced, and `note` is a line
/// for the person rather than an error code — a busy device or a value the backend
/// refused is otherwise invisible until the scan comes out wrong.
pub struct View<'a> {
    pub scanner: &'a Scanner,
    pub chosen: &'a Form,
    pub note: Option<&'a str>,
    pub preview: Option<&'a str>,
}

const STYLE: &str = "<style>\
 body{font:14px/1.6 system-ui,sans-serif;margin:2rem auto;max-width:34rem;padding:0 1rem;color:#111}\
 h1{font-size:1.25rem}\
 table{border-collapse:collapse;width:100%}\
 th{text-align:left;font-weight:600;padding:.35rem .5rem .35rem 0;white-space:nowrap}\
 td{padding:.35rem 0}\
 select{width:100%;font:inherit;padding:.3rem}\
 .buttons{display:flex;flex-wrap:wrap;gap:.5rem;margin:1rem 0}\
 input[type=submit]{font:inherit;padding:.5rem .9rem;border:1px solid #06c;border-radius:.4rem;\
 background:#06c;color:#fff;cursor:pointer}\
 input[type=submit].ghost{background:#fff;color:#06c}\
 #note{min-height:1.2em;margin:.6rem 0;color:#a30;font-size:.9rem}\
 #preview img{max-width:100%;border:1px solid #ccc}\
 details{margin-top:1.5rem;font-size:.85rem;color:#555}\
 code{background:#eee;padding:.1rem .3rem}\
 a{color:#06c}</style>";

/// The scan page for one device: five choices, two buttons, and the last preview.
pub fn scanner_page(view: &View) -> String {
    let scanner = view.scanner;
    let path = scanner.path();
    let model = escape(scanner.make_and_model());
    let mut out = format!(
        "<!doctype html>\r\n<html lang=\"en\">\r\n<meta charset=utf-8>\r\n\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\r\n\
         <title>{model}</title>\r\n{STYLE}\r\n\
         <h1>{model}</h1>\r\n\
         <form method=\"post\" action=\"{}\" enctype=\"application/x-www-form-urlencoded\">\r\n\
         <table>\r\n",
        escape(&path)
    );

    let formats: Vec<String> = scanner.document_formats().to_vec();
    let colors: Vec<String> = scanner.color_modes().to_vec();
    let sources: Vec<String> = scanner.input_sources().to_vec();
    let papers: Vec<String> = form::papers(scanner)
        .iter()
        .map(|paper| paper.to_string())
        .collect();
    let resolutions: Vec<String> = scanner
        .form_resolutions()
        .iter()
        .map(|res| format!("{res:.0} dpi"))
        .collect();
    let resolution_default = format!("{} dpi", form::default_resolution(scanner));

    // The defaults are `form`'s, which is what a ticket says when the field is
    // missing — so the entry shown is the entry sent.
    for (label, name, choices, wanted) in [
        ("Format", "DocumentFormat", &formats, crate::scanner::MIME_JPEG),
        ("Colour", "ColorMode", &colors, form::default_color(scanner)),
        ("Feeding", "InputSource", &sources, form::default_source(scanner)),
        ("Paper", "PaperSize", &papers, form::default_paper(scanner)),
        ("Resolution", "Resolution", &resolutions, &resolution_default),
    ] {
        let wanted = view
            .chosen
            .value(name)
            .filter(|v| !v.is_empty())
            .unwrap_or(wanted);
        out.push_str(&row(label, name, &choices, wanted));
    }

    out.push_str(
        "</table>\r\n<p class=\"buttons\">\
         <input type=\"submit\" name=\"download\" value=\"Scan and download\">\
         <input type=\"submit\" name=\"preview\" class=\"ghost\" value=\"Update preview\">\
         </p>\r\n",
    );
    out.push_str(&format!(
        "<p id=\"note\">{}</p>\r\n",
        escape(&note(view).unwrap_or_default())
    ));
    out.push_str("</form>\r\n");

    if let Some(uri) = view.preview {
        out.push_str(&format!(
            "<div id=\"preview\"><img src=\"{}\" alt=\"Preview\"></div>\r\n",
            escape(uri)
        ));
    }
    out.push_str(&debug_block(scanner, &path));
    out.push_str("</html>\r\n");
    out
}

/// A dropdown whose selected entry is what the last post said, with the label kept
/// plain text and the value quoted, so a device that names an option with a quote in
/// it cannot end the attribute.
fn row(label: &str, name: &str, choices: &[String], wanted: &str) -> String {
    let mut out = format!(
        "<tr><th scope=\"row\">{label}</th><td><select name=\"{name}\">\r\n"
    );
    for choice in choices {
        let selected = if choice == wanted { " selected" } else { "" };
        out.push_str(&format!(
            "<option value=\"{}\"{selected}>{}</option>\r\n",
            escape(choice),
            escape(choice)
        ));
    }
    if !wanted.is_empty() && !choices.iter().any(|c| c == wanted) {
        // The person asked for something this device does not list. Show it rather
        // than quietly selecting the first entry: `job::want` snaps it and says so,
        // and a page that hides that is a page nobody trusts.
        out.push_str(&format!(
            "<option value=\"{}\" selected>{} (not offered)</option>\r\n",
            escape(wanted),
            escape(wanted)
        ));
    }
    out.push_str("</select></td></tr>\r\n");
    out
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
    let format = view
        .chosen
        .or("DocumentFormat", crate::scanner::MIME_JPEG);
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

/// The part a person does not need and a bug report does: which device this is, and
/// where the machine-readable documents are.
fn debug_block(scanner: &Scanner, path: &str) -> String {
    let path = escape(path);
    format!(
        "<details><summary>Device</summary>\r\n<ul>\r\n\
         <li><code>{}</code></li>\r\n<li>UUID <code>{}</code></li>\r\n\
         <li><a href=\"{path}/ScannerCapabilities\">ScannerCapabilities</a> · \
         <a href=\"{path}/ScannerStatus\">ScannerStatus</a></li>\r\n\
         </ul>\r\n</details>\r\n",
        escape(scanner.device_name()),
        escape(&scanner.uuid()),
    )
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
        let scanner = scanner(l3210());
        let form = Form::default();
        let html = scanner_page(&View {
            scanner: &scanner,
            chosen: &form,
            note: None,
            preview: None,
        });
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
    /// string.
    #[test]
    fn neither_a_device_name_nor_a_posted_value_ends_a_tag() {
        let scanner = scanner(l3210());
        let posted = Form::parse(b"Resolution=%22%3E%3Cscript%3E&PaperSize=A4+Portrait");
        let html = scanner_page(&View {
            scanner: &scanner,
            chosen: &posted,
            note: None,
            preview: None,
        });
        assert!(!html.contains("<script>"), "{html}");
        assert!(html.contains("&quot;&gt;"), "{html}");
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
        });
        assert!(html.contains("one PDF per page"), "{html}");
    }
}
