//! The administrative HTML pages.
//!
//! Upstream ships a JavaScript app that scans from a browser; what this has to
//! provide today is a page a person can open to confirm the daemon sees their
//! scanner, plus the endpoints the app would use. The device list and the links
//! are the part that has to be right.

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

/// The page a phone opens when the user taps the scanner in the print dialog:
/// what it can do, and where to ask it.
pub fn scanner_page(scanner: &crate::scanner::Scanner) -> String {
    let path = scanner.path();
    let list = |items: &[String]| items.join(", ");
    let mut out = String::from(
        "<!doctype html>\r\n<html lang=\"en\">\r\n<meta charset=utf-8>\r\n\
         <style>body{font:14px/1.6 system-ui,sans-serif;margin:2rem auto;max-width:44rem;padding:0 1rem}\
         h1{font-size:1.3rem}dt{font-weight:600;margin-top:.6rem}dd{margin:0}\
         code{background:#eee;padding:.1rem .3rem}</style>\r\n",
    );
    out.push_str(&format!(
        "<title>{}</title>\r\n<h1>{}</h1>\r\n<dl>\r\n",
        escape(scanner.make_and_model()),
        escape(scanner.make_and_model()),
    ));
    for (term, value) in [
        ("Device", scanner.device_name().to_string()),
        ("UUID", scanner.uuid()),
        ("Input sources", list(scanner.input_sources())),
        ("Color modes", list(scanner.color_modes())),
        ("Document formats", list(scanner.document_formats())),
    ] {
        out.push_str(&format!(
            "<dt>{}</dt><dd>{}</dd>\r\n",
            term,
            escape(&value)
        ));
    }
    out.push_str("</dl>\r\n<p><a href=\"");
    out.push_str(&esc(&path));
    out.push_str("/ScannerCapabilities\">ScannerCapabilities</a> · <a href=\"");
    out.push_str(&esc(&path));
    out.push_str("/ScannerStatus\">ScannerStatus</a></p>\r\n</html>\r\n");
    out
}

fn esc(path: &str) -> String {
    escape(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::Scanner;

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

    #[test]
    fn the_scanner_page_lists_what_the_device_can_do() {
        let scanner = Scanner::new(crate::scanner::fixture::stub(), "", 1).unwrap();
        let html = scanner_page(&scanner);
        assert!(html.contains("EPSON L3210 Series"), "{html}");
        assert!(html.contains("stub:flat"), "{html}");
        assert!(html.contains("/ScannerStatus"), "{html}");
    }
}
