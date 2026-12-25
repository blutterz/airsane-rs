//! `ignore.conf`: the device names not to serve, one regular expression per line.
//!
//! The file exists to break loops. An `escl:` backend talks eSCL to something that
//! is itself an eSCL server — often this daemon's own predecessor — and every
//! scanner found that way announces another path to the same glass. `escl:.*` and
//! `airscan:.*` in the shipped file are what keeps the list to the machines on the
//! cable.

use regex::Regex;
use std::io;
use std::path::Path;

/// A line that is not a pattern: a comment in either spelling, and anything indented,
/// which upstream treats as a comment because it looks at the first character and not
/// the first token.
fn is_comment(line: &str) -> bool {
    line.starts_with('#') || line.starts_with("//") || line.starts_with(' ')
}

/// The compiled list, and the lines that could not be compiled.
pub struct IgnoreList {
    patterns: Vec<Regex>,
    warnings: Vec<String>,
}

impl IgnoreList {
    pub fn load(path: &Path) -> io::Result<IgnoreList> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(IgnoreList::empty()),
            Err(e) => return Err(e),
        };
        Ok(IgnoreList::parse(&text))
    }

    /// No file, no filtering — which is also what a file of only comments says.
    pub fn empty() -> IgnoreList {
        IgnoreList {
            patterns: Vec::new(),
            warnings: Vec::new(),
        }
    }

    pub fn parse(text: &str) -> IgnoreList {
        let mut list = IgnoreList::empty();
        for line in text.lines() {
            if is_comment(line) {
                continue;
            }
            // Whole-string match, as `std::regex_match` is. Without the anchor
            // around it, a pattern as short as an empty line — or as loose as
            // `escl` — would match every device that merely contains it, and the
            // result is a scanner that has quietly disappeared.
            match Regex::new(&format!("^(?:{line})$")) {
                Ok(re) => list.patterns.push(re),
                Err(e) => list
                    .warnings
                    .push(format!("ignore-list: {line}: {e}")),
            }
        }
        list
    }

    pub fn is_ignored(&self, sane_name: &str) -> bool {
        self.patterns.iter().any(|re| re.is_match(sane_name))
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The live `/etc/airsane/ignore.conf`.
    const SHIPPED: &str = "\
# ignore SANE eSCL backends to avoid loops
escl:.*
airscan:.*
";

    #[test]
    fn the_shipped_file_hides_the_backends_that_talk_to_us() {
        let list = IgnoreList::parse(SHIPPED);
        assert!(list.warnings().is_empty());
        assert!(list.is_ignored("escl:Epson_L3210_series:192.168.1.4"));
        assert!(list.is_ignored("airscan:epson:ES022A"));
        assert!(!list.is_ignored("epsonscan2:L3210 Series:003:004:esci2:usb:ES022A:4488"));
        // A backend whose name merely contains the pattern survives, because the
        // match is of the whole name.
        assert!(!list.is_ignored("net:escl:192.168.1.4"));
    }

    #[test]
    fn comments_come_in_three_spellings() {
        let list = IgnoreList::parse("# one\n// two\n  three: .*\nescl:.*\n");
        assert!(!list.is_ignored("one"));
        assert!(!list.is_ignored("two"));
        assert!(!list.is_ignored("three: x"));
        assert!(list.is_ignored("escl:0"));
    }

    /// A blank line is an empty pattern. Anchored, it matches no device; left loose
    /// it would match all of them, which is the difference between an empty file and
    /// a scanner list that is.
    #[test]
    fn a_blank_line_hides_nothing() {
        let list = IgnoreList::parse("\n");
        assert!(!list.is_ignored("genesys:USB:1"));
    }

    #[test]
    fn a_pattern_that_cannot_be_compiled_is_said_and_dropped() {
        // Upstream lets `std::regex_error` escape here and the daemon dies with it.
        let list = IgnoreList::parse("escl:(\nairscan:.*\n");
        assert_eq!(list.warnings().len(), 1);
        assert!(list.warnings()[0].contains("escl:("));
        assert!(!list.is_ignored("escl:x"));
        assert!(list.is_ignored("airscan:x"));
    }

    #[test]
    fn a_missing_file_hides_nothing() {
        let list = IgnoreList::load(Path::new("/nonexistent/ignore.conf")).unwrap();
        assert!(!list.is_ignored("anything"));
    }
}
