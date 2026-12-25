//! `options.conf`: what to write into a scanner's SANE options, plus the handful
//! of keys the daemon keeps for itself.
//!
//! The file is not a list of globals. A `device <regex>` line opens a section, and
//! everything after it belongs to the scanners the pattern names until the next
//! such line; keys ahead of the first section are global. The patterns are regular
//! expressions matched against the whole of either the SANE device name or the
//! `"vendor model"` string — `genesys:.*` is a prefix because the match is anchored
//! at the end, not because `.*` was decorative.

use regex::Regex;
use std::io;
use std::path::{Path, PathBuf};

/// One `key value` line, both sides trimmed of the whitespace around them.
pub type Pair = (String, String);

/// A `device` section and the compiled form of its pattern.
#[derive(Clone)]
struct Section {
    /// `None` when the pattern is not one this regex engine can run. The section is
    /// then skipped and said so, rather than applied to everything or to nothing in
    /// silence; upstream lets `std::regex_error` escape and the daemon dies, which
    /// is one of the ways a scanner turns out to take a whole daemon with it.
    matcher: Option<Regex>,
    options: Vec<Pair>,
}

/// The parsed file. `Clone` because a server owns the answers it gives per device,
/// and the daemon that built it has gone on to something else.
#[derive(Clone)]
pub struct OptionsFile {
    /// Where a relative `icon` is looked for: upstream resolves it against the
    /// directory of the file, not the daemon's working directory.
    dir: PathBuf,
    globals: Vec<Pair>,
    sections: Vec<Section>,
    warnings: Vec<String>,
}

/// What one scanner ends up with: the globals, then every section that named it, in
/// file order.
#[derive(Debug, Clone)]
pub struct ScannerOptions {
    pub icon: Option<PathBuf>,
    /// `note` and `location` are two spellings of one field, which only the mDNS
    /// `note` record reads. It falls back to the hostname where it is unset.
    pub note: Option<String>,
    /// 1.0 leaves the samples alone, which is why upstream compares against it
    /// exactly before building a table.
    pub gray_gamma: f64,
    pub color_gamma: f64,
    /// Ask the backend for colour and average it down to gray, for the scanners
    /// whose gray mode is unusable. Upstream's `synthesize-gray yes` accepts `yes`
    /// as well as `true`, and that spelling is in the shipped example file.
    pub synthesize_gray: bool,
    /// Every other key, verbatim, in the order it should be written to the backend.
    /// A key that is not a SANE option is logged and skipped by the scanner, as it
    /// is upstream.
    pub sane: Vec<Pair>,
}

impl Default for ScannerOptions {
    fn default() -> ScannerOptions {
        ScannerOptions {
            icon: None,
            note: None,
            gray_gamma: 1.0,
            color_gamma: 1.0,
            synthesize_gray: false,
            sane: Vec::new(),
        }
    }
}

/// `std::atof`: the leading number, and zero when there is not one to read.
fn number(text: &str) -> f64 {
    let mut end = text.len();
    while end > 0 && !text[..end].trim_end().parse::<f64>().is_ok() {
        end -= 1;
    }
    text[..end].trim_end().parse::<f64>().unwrap_or(0.0)
}

impl OptionsFile {
    /// An absent file is not an error; the daemon runs with no overrides and the
    /// shipped default path is not created by anything.
    pub fn load(path: &Path) -> io::Result<OptionsFile> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(OptionsFile::empty()),
            Err(e) => return Err(e),
        };
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Ok(OptionsFile::parse(&text, &dir))
    }

    /// A file that is not there at all, which is the same as one with only comments.
    pub fn empty() -> OptionsFile {
        OptionsFile {
            dir: PathBuf::from("."),
            globals: Vec::new(),
            sections: Vec::new(),
            warnings: Vec::new(),
        }
    }

    pub fn parse(text: &str, dir: &Path) -> OptionsFile {
        let mut file = OptionsFile {
            dir: dir.to_path_buf(),
            globals: Vec::new(),
            sections: Vec::new(),
            warnings: Vec::new(),
        };
        for line in text.lines() {
            // Leading whitespace is swallowed before the line is looked at, so an
            // indented `#` is a comment and an indented key is a key.
            let line = line.trim_start();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((name, rest)) = line.split_once(char::is_whitespace) else {
                continue;
            };
            let value = rest.trim();
            if value.is_empty() {
                continue;
            }
            if name == "device" {
                let matcher = match Regex::new(&format!("^(?:{value})$")) {
                    Ok(re) => Some(re),
                    Err(e) => {
                        file.warnings
                            .push(format!("device {value}: {e}"));
                        None
                    }
                };
                file.sections.push(Section {
                    matcher,
                    options: Vec::new(),
                });
                continue;
            }
            match file.sections.last_mut() {
                Some(section) => section.options.push((name.to_string(), value.to_string())),
                None => file.globals.push((name.to_string(), value.to_string())),
            }
        }
        file
    }

    /// The options that apply to the scanner with this SANE name and this
    /// `"vendor model"` string.
    pub fn for_scanner(&self, sane_name: &str, make_and_model: &str) -> ScannerOptions {
        let mut out = ScannerOptions::default();
        for pair in &self.globals {
            out.apply(pair, &self.dir);
        }
        for section in &self.sections {
            let Some(matcher) = &section.matcher else {
                continue;
            };
            if matcher.is_match(sane_name) || matcher.is_match(make_and_model) {
                for pair in &section.options {
                    out.apply(pair, &self.dir);
                }
            }
        }
        out
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

impl ScannerOptions {
    /// The PNG the file names, read once. Upstream opens it on every request
    /// (`server.cpp:597`) and logs `could not open …` each time; reading it at
    /// startup says the same thing once, and makes a missing icon cost nothing to
    /// serve. The error keeps its path for the caller's log line.
    pub fn read_icon(&self) -> Result<Option<Vec<u8>>, (PathBuf, io::Error)> {
        let Some(path) = &self.icon else {
            return Ok(None);
        };
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) => Err((path.clone(), e)),
        }
    }

    fn apply(&mut self, (name, value): &Pair, dir: &Path) {
        match name.as_str() {
            "icon" => {
                let path = Path::new(value);
                self.icon = Some(if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    dir.join(path)
                });
            }
            "note" | "location" => self.note = Some(value.to_string()),
            "gray-gamma" => self.gray_gamma = number(value),
            "color-gamma" => self.color_gamma = number(value),
            "synthesize-gray" => self.synthesize_gray = value == "true" || value == "yes",
            // Not a daemon key: a SANE option name, written verbatim.
            _ => self.sane.push((name.clone(), value.clone())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The live `/etc/airsane/options.conf`, which is the file the comparison has
    /// to survive: a relative icon, two gammas that are not 1.0, and a section that
    /// names one vendor's backend.
    const SHIPPED: &str = "\
# Example options.conf file for airsane
icon Gnome-scanner.png
#location 2nd Floor Office

# Compensate for OS-side gamma correction with gamma = 1.8 = 1/0.555555
gray-gamma 0.555555
color-gamma 0.555555

# Use synthesized gray when scanning from the genesys backend
device genesys:.*
synthesize-gray yes
";

    fn shipped() -> OptionsFile {
        OptionsFile::parse(SHIPPED, Path::new("/etc/airsane"))
    }

    #[test]
    fn globals_apply_to_every_scanner_and_a_section_to_the_ones_it_names() {
        let file = shipped();
        assert!(file.warnings().is_empty());

        let epson = file.for_scanner(
            "epsonscan2:L3210 Series:003:004:esci2:usb:ES022A:4488",
            "EPSON L3210 Series",
        );
        assert_eq!(epson.icon, Some(PathBuf::from("/etc/airsane/Gnome-scanner.png")));
        assert!((epson.gray_gamma - 0.555555).abs() < 1e-9);
        assert!((epson.color_gamma - 0.555555).abs() < 1e-9);
        assert!(!epson.synthesize_gray, "the section names genesys, not epson");
        assert!(epson.sane.is_empty());
        assert_eq!(epson.note, None, "location is commented out");

        let kodak = file.for_scanner("genesys:USB:foo", "Kodak i85");
        assert!(kodak.synthesize_gray);
        // Globals come first, so a scanner in a section still has the icon.
        assert_eq!(kodak.icon, Some(PathBuf::from("/etc/airsane/Gnome-scanner.png")));
    }

    /// The pattern is a whole-string match against either name, which is the only
    /// reason `genesys:.*` reads like a prefix.
    #[test]
    fn a_device_pattern_is_a_whole_match_on_either_name() {
        let file = OptionsFile::parse(
            "device genesys:.*\nsynthesize-gray true",
            Path::new("/etc/airsane"),
        );
        assert!(file
            .for_scanner("genesys:USB:1", "Whatever")
            .synthesize_gray);
        assert!(!file.for_scanner("epson2:USB:1", "Whatever").synthesize_gray);
        // The anchor is at the end of the whole name, which a trailing `.*` hides.
        // This is the difference between `genesys:USB:1` as a pattern and as a prefix.
        let exact = OptionsFile::parse(
            "device genesys:USB:1\nsynthesize-gray true",
            Path::new("/etc/airsane"),
        );
        assert!(exact.for_scanner("genesys:USB:1", "Whatever").synthesize_gray);
        assert!(!exact
            .for_scanner("genesys:USB:1 or another", "Whatever")
            .synthesize_gray);

        // Matched against `vendor model` as well, which is how a name that hides
        // the backend is still reachable.
        let by_model = OptionsFile::parse(
            "device .* L3210.*\nicon /tmp/x.png",
            Path::new("/etc/airsane"),
        );
        assert_eq!(
            by_model
                .for_scanner("nonsense:0", "EPSON L3210 Series")
                .icon,
            Some(PathBuf::from("/tmp/x.png"))
        );
    }

    /// `note` and `location` are one field; whichever of the two comes last wins.
    #[test]
    fn note_and_location_are_the_same_key() {
        let file = OptionsFile::parse(
            "note first\nlocation second\ndevice a:.*\nnote third",
            Path::new("/etc/airsane"),
        );
        assert_eq!(file.for_scanner("a:1", "").note.as_deref(), Some("third"));
        assert_eq!(file.for_scanner("b:1", "").note.as_deref(), Some("second"));
    }

    #[test]
    fn an_absolute_icon_is_left_where_it_is() {
        let file = OptionsFile::parse("icon /srv/icon.png", Path::new("/etc/airsane"));
        assert_eq!(file.for_scanner("x", "").icon, Some(PathBuf::from("/srv/icon.png")));
    }

    /// Anything that is not one of the daemon's own keys is a SANE option, in order,
    /// with repeats kept: two writes to one option mean the last one holds.
    #[test]
    fn every_other_key_goes_to_the_backend() {
        let file = OptionsFile::parse(
            "resolution 300\ndevice epson.*\nbrightness -4\nresolution 600",
            Path::new("/etc/airsane"),
        );
        let opts = file.for_scanner("epson2:USB:1", "");
        assert_eq!(
            opts.sane,
            [
                ("resolution".to_string(), "300".to_string()),
                ("brightness".to_string(), "-4".to_string()),
                ("resolution".to_string(), "600".to_string()),
            ]
        );
    }

    /// A section that opens never closes, so keys after the last `device` line are
    /// not global however much they read like it.
    #[test]
    fn sections_do_not_end() {
        let file = OptionsFile::parse(
            "device a:.*\nicon /1.png\ndevice b:.*\nicon /2.png",
            Path::new("/etc/airsane"),
        );
        assert_eq!(
            file.for_scanner("a:1", "").icon,
            Some(PathBuf::from("/1.png"))
        );
        assert_eq!(
            file.for_scanner("b:1", "").icon,
            Some(PathBuf::from("/2.png"))
        );
        assert_eq!(file.for_scanner("c:1", "").icon, None);
    }

    #[test]
    fn a_pattern_this_engine_cannot_run_is_said_and_skipped() {
        // A look-ahead is ECMAScript and not Rust regex; the file still loads and
        // the rest of it still applies.
        let file = OptionsFile::parse(
            "device (?=escl)\nicon /bad.png\nresolution 300",
            Path::new("/etc/airsane"),
        );
        assert_eq!(file.warnings().len(), 1);
        assert!(file.warnings()[0].contains("escl"));
        let opts = file.for_scanner("escl:whatever", "");
        assert_eq!(opts.icon, None);
        // The keys under it are part of the unusable section, not globals.
        assert!(opts.sane.is_empty());
    }

    #[test]
    fn gamma_is_read_the_way_atof_reads_it() {
        let file = OptionsFile::parse(
            "gray-gamma 1.8 extra\ncolor-gamma 0.5\n",
            Path::new("/etc/airsane"),
        );
        let opts = file.for_scanner("", "");
        assert!((opts.gray_gamma - 1.8).abs() < 1e-9);
        assert!((opts.color_gamma - 0.5).abs() < 1e-9);

        let file = OptionsFile::parse("gray-gamma nonsense", Path::new("/etc/airsane"));
        assert_eq!(file.for_scanner("", "").gray_gamma, 0.0);
    }

    #[test]
    fn a_missing_file_is_no_file_rather_than_a_failure() {
        let file = OptionsFile::load(Path::new("/nonexistent/options.conf")).unwrap();
        let opts = file.for_scanner("genesys:1", "x");
        assert_eq!(opts.gray_gamma, 1.0);
        assert!(opts.sane.is_empty());
    }

    #[test]
    fn blank_and_indented_lines_are_skipped() {
        let file = OptionsFile::parse("\n   \n   # icon /x.png\nicon /y.png", Path::new("/"));
        assert_eq!(
            file.for_scanner("", "").icon,
            Some(PathBuf::from("/y.png"))
        );
    }
}
