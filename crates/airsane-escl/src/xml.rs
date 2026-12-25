//! eSCL XML writing.
//!
//! AirSane emits every document with `\r\n` after each element and a
//! single-quoted XML declaration. Clients do not care, but byte-for-byte
//! comparison against the C++ daemon does — that comparison is how this
//! reimplementation is validated.

pub const NS_PWG: &str = "http://www.pwg.org/schemas/2010/12/sm";
/// Slashes, not dashes — `scanner.cpp:275`, and confirmed against the document
/// the daemon on the box actually serves.
pub const NS_SCAN: &str = "http://schemas.hp.com/imaging/escl/2011/05/03";
pub const XML_DECL: &str = "<?xml version='1.0' encoding='UTF-8'?>\r\n";

/// `xmlEscape` — the five characters it replaces, and nothing else.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

/// A document under construction. Every method appends a complete line.
pub struct Writer {
    out: String,
}

impl Writer {
    pub fn new() -> Writer {
        Writer {
            out: String::with_capacity(2048),
        }
    }

    pub fn decl(&mut self) {
        self.out.push_str(XML_DECL);
    }

    pub fn open(&mut self, tag: &str) {
        self.line(&format!("<{tag}>"));
    }

    /// `<scan:SettingProfile name='0'>`, the one attributed form eSCL uses.
    pub fn open_attr(&mut self, tag: &str, name: &str, value: &str) {
        self.line(&format!("<{tag} {name}='{}'>", escape(value)));
    }

    pub fn close(&mut self, tag: &str) {
        self.line(&format!("</{tag}>"));
    }

    pub fn elem(&mut self, tag: &str, text: &str) {
        self.line(&format!("<{tag}>{}</{tag}>", escape(text)));
    }

    /// For values that are already safe: UUIDs, numbers, MIME types.
    pub fn raw(&mut self, tag: &str, text: &str) {
        self.line(&format!("<{tag}>{text}</{tag}>"));
    }

    pub fn empty(&mut self, tag: &str) {
        self.line(&format!("<{tag} />"));
    }

    pub fn text(mut self) -> String {
        self.out.shrink_to_fit();
        self.out
    }

    fn line(&mut self, s: &str) {
        self.out.push_str(s);
        self.out.push_str("\r\n");
    }
}

impl Default for Writer {
    fn default() -> Writer {
        Writer::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_the_five_xml_characters() {
        assert_eq!(
            escape(r#"a"b'c&d<e>f"#),
            "a&quot;b&apos;c&amp;d&lt;e&gt;f"
        );
    }

    #[test]
    fn every_element_is_a_line_terminated_by_crlf() {
        let mut w = Writer::new();
        w.decl();
        w.open("scan:x");
        w.raw("pwg:Version", "2.0");
        w.close("scan:x");
        assert_eq!(
            w.text(),
            "<?xml version='1.0' encoding='UTF-8'?>\r\n<scan:x>\r\n<pwg:Version>2.0</pwg:Version>\r\n</scan:x>\r\n"
        );
    }

    #[test]
    fn attribute_values_are_quoted_and_escaped() {
        let mut w = Writer::new();
        w.open_attr("scan:SettingProfile", "name", "0");
        assert_eq!(w.text(), "<scan:SettingProfile name='0'>\r\n");
    }

    #[test]
    fn text_content_is_escaped_but_raw_content_is_not() {
        let mut w = Writer::new();
        w.elem("pwg:MakeAndModel", "EPSON <L3210>");
        w.raw("scan:UUID", "8dc14460-bdc0-5805-9ce7-68998da5427d");
        let text = w.text();
        assert!(text.contains("EPSON &lt;L3210&gt;"), "{text}");
        assert!(text.contains(">8dc14460-bdc0-5805-9ce7-68998da5427d</scan:UUID>"), "{text}");
    }
}
