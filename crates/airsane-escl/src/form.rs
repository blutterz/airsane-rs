//! Reading an `application/x-www-form-urlencoded` body, and the same encoding in a query.
//!
//! Three callers, and only one of them is a page this daemon writes. The front end's rename
//! posts `newName` as urlencoded when it is not `application/json` (`api.rs:new_name`), and two
//! more arrive as a query string: the language switcher puts `lang=` there (`i18n.rs:negotiate`)
//! and the scheme switcher puts `theme=` (`status.rs:decide`). Both bodies are small and both
//! arrive from a browser, so the parser is the boring half: split on `&`, split each pair on the
//! first `=`, decode.
//!
//! A body that is not urlencoded is an empty form rather than a refusal. Nothing here is a
//! reason to turn a request down — the caller decides what a missing field means.

/// The fields of an `application/x-www-form-urlencoded` body, in the order they came.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(body: &str) -> Form {
        Form::parse(body.as_bytes())
    }

    /// The shape a browser posts: `+` for the spaces in a filename, `%2F` for the ones a
    /// path carries, and a name that appears once.
    #[test]
    fn a_posted_body_is_read_as_the_browser_sent_it() {
        let form = fields("newName=%E4%B8%AD+text.jpg&oldName=a%2Fb.jpg");
        assert_eq!(form.value("newName"), Some("中 text.jpg"));
        assert_eq!(form.value("oldName"), Some("a/b.jpg"));
        assert_eq!(form.value("missing"), None);
    }

    /// A body that is not a form is not a reason to refuse a request, and a `%` that is
    /// not the start of an escape must not be read as one — neither by cutting the
    /// body at a byte that is not a character boundary nor by dropping it.
    #[test]
    fn a_body_that_is_not_a_form_posts_nothing() {
        for junk in ["", "&&", "=only=a=value", "%zz", "no-terminator-%c3"].iter() {
            assert_eq!(fields(junk).value("preview"), None, "{junk:?}");
        }
        assert_eq!(fields("a=%zz").value("a"), Some("%zz"));
        assert_eq!(fields("a=%25").value("a"), Some("%"));
        assert_eq!(fields("t=%E4%B8%AD").value("t"), Some("中"));
        assert_eq!(fields("a=x%y\u{4e2d}").value("a"), Some("x%y中"));
    }
}
