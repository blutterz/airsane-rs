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

/// Every element with text, in document order, as `(local name, text)`.
///
/// This reads what clients send rather than what the schema allows: a request
/// body arrives with namespace prefixes we cannot predict, with attributes, with
/// self-closing tags and sometimes cut off in the middle by a client that hung
/// up. None of that may cost a scan — an unparsed `ScanResolution` means the
/// device scans at whatever the last job left, which reads as a broken daemon.
/// So an element that cannot be read is skipped, and the only error this
/// function can report is the list of what it did not understand.
pub fn elements(body: &[u8]) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(body);
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    // Elements whose end tag has not been seen yet, with the text so far.
    let mut open: Vec<(String, String)> = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'<' if bytes[at..].starts_with(b"<!--") => {
                at = bytes[at..]
                    .windows(3)
                    .position(|w| w == b"-->")
                    .map_or(bytes.len(), |p| at + p + 3);
            }
            b'<' if bytes[at..].starts_with(b"<!") || bytes[at..].starts_with(b"<?") => {
                at = find(bytes, b'>', at).map_or(bytes.len(), |p| p + 1);
            }
            b'<' if bytes.get(at + 1) == Some(&b'/') => {
                let end = find(bytes, b'>', at).unwrap_or(bytes.len());
                if let Some((name, content)) = open.pop() {
                    let content = content.trim();
                    if !content.is_empty() {
                        out.push((name, unescape(content)));
                    }
                }
                at = end + 1;
            }
            b'<' => {
                let (name, after, self_closed) = match tag(bytes, at) {
                    Some(read) => read,
                    // A `<` that does not start a tag is a client that sent us
                    // something other than XML; the rest of the body is noise.
                    None => break,
                };
                at = after;
                if self_closed {
                    continue;
                }
                open.push((local(&name), String::new()));
            }
            _ => {
                let end = find(bytes, b'<', at).unwrap_or(bytes.len());
                if let Some((_, content)) = open.last_mut() {
                    content.push_str(&text[at..end]);
                }
                at = end;
            }
        }
    }
    out
}

/// The name of a start tag, the offset just past its `>`, and whether it closed
/// itself. Attributes are skipped whole: eSCL uses exactly one (`name='0'`) and
/// it is never one we need.
fn tag(bytes: &[u8], from: usize) -> Option<(String, usize, bool)> {
    let mut at = from + 1;
    let mut name = String::new();
    while at < bytes.len() {
        let c = bytes[at] as char;
        match c {
            ' ' | '\t' | '\r' | '\n' => break,
            '>' => return Some((name, at + 1, false)),
            '/' => {
                // `<pwg:Foo/>`, and not a `/` inside an attribute value.
                let end = find(bytes, b'>', at).unwrap_or(bytes.len());
                return Some((name, end + 1, true));
            }
            _ => {
                if c == '"' || c == '\'' {
                    at = find(bytes, c as u8, at + 1).map_or(bytes.len(), |p| p + 1);
                    continue;
                }
                name.push(c);
                at += 1;
            }
        }
    }
    if name.is_empty() {
        return None;
    }
    let end = find(bytes, b'>', at).unwrap_or(bytes.len());
    Some((
        name,
        end + 1,
        bytes.get(end.saturating_sub(1)) == Some(&b'/'),
    ))
}

fn find(bytes: &[u8], needle: u8, from: usize) -> Option<usize> {
    bytes[from..]
        .iter()
        .position(|b| *b == needle)
        .map(|p| from + p)
}

/// `pwg:ColorMode` is `ColorMode`. A client that declares no prefix at all is
/// equally welcome.
fn local(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_string()
}

/// The inverse of [`escape`], for the values that can carry markup characters:
/// a document name on a `pwg:MediaType` is the only realistic case.
fn unescape(text: &str) -> String {
    const ENTITIES: [(&str, char); 5] = [
        ("&quot;", '"'),
        ("&apos;", '\''),
        ("&amp;", '&'),
        ("&lt;", '<'),
        ("&gt;", '>'),
    ];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        match ENTITIES.iter().find(|(e, _)| tail.starts_with(e)) {
            Some((entity, c)) => {
                out.push(*c);
                rest = &tail[entity.len()..];
            }
            // Not one of the five: keep the ampersand and move one character,
            // rather than losing the rest of a value to a client's stray `&`.
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod reader_tests {
    use super::elements;

    #[test]
    fn prefixes_and_attributes_do_not_hide_a_value() {
        let body = b"<?xml version='1.0'?>\
            <psk:ScanSettings xmlns:psk='urn:x' xmlns:pwg='urn:y'>\
              <pwg:ColorMode escalates='no'>RGB</pwg:ColorMode>\
              <pwg:ScanResolution>300</pwg:ScanResolution>\
            </psk:ScanSettings>";
        assert_eq!(
            elements(body),
            vec![
                ("ColorMode".into(), "RGB".into()),
                ("ScanResolution".into(), "300".into()),
            ]
        );
    }

    #[test]
    fn whitespace_and_empty_elements_are_not_values() {
        let body = b"<a>\n   <b>  x  </b><c></c><d/>\n</a>";
        assert_eq!(elements(body), vec![("b".into(), "x".into())]);
    }

    #[test]
    fn comments_and_declarations_are_skipped() {
        let body = b"<a><!-- <b>tricky</b> --><!DOCTYPE a><b>1</b></a>";
        assert_eq!(elements(body), vec![("b".into(), "1".into())]);
    }

    #[test]
    fn a_body_cut_off_mid_element_still_yields_what_arrived() {
        // The value came through; only its end tag did not. Refusing it would
        // leave the scan at the previous job's resolution.
        let body = b"<a><b>1</b><c>2</";
        assert_eq!(
            elements(body),
            vec![("b".into(), "1".into()), ("c".into(), "2".into())]
        );
        // An element that never got its text is not a value.
        assert_eq!(elements(b"<a><b>1</b><c>"), vec![("b".into(), "1".into())]);
    }

    #[test]
    fn nested_text_belongs_to_the_element_that_carries_it() {
        let body = b"<a>head<b>1</b>tail</a>";
        assert_eq!(
            elements(body),
            vec![("b".into(), "1".into()), ("a".into(), "headtail".into())]
        );
    }

    #[test]
    fn the_five_entities_come_back_and_a_stray_ampersand_survives() {
        let body = b"<a>x&amp;&lt;&gt;&quot;&apos;y</a><b>75% & 50</b>";
        assert_eq!(
            elements(body),
            vec![
                ("a".into(), "x&<>\"'y".into()),
                ("b".into(), "75% & 50".into()),
            ]
        );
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
