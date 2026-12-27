//! The one page this daemon still writes itself.
//!
//! The scan form used to live here (`page.rs`, 953 lines, two askama templates, its own
//! stylesheet) on the theory that a browser needs a form and two buttons. The front end in
//! `ui/` answered that better, so the form became a second UI to keep in step with the first
//! — and one it could never catch up to, because batching, thumbnails and re-rendering a
//! preview are browser behaviour. What is left is the thing no client can answer for itself:
//! is the daemon up, what is on the USB, and where the front end was supposed to be.
//!
//! Everything here is escaped with [`crate::xml::escape`]. Device names come out of the
//! backend, so they are input like any other, and the escaping that keeps XML honest keeps
//! HTML honest too — the five characters are a subset of what both need.

use crate::i18n::Lang;
use crate::xml::escape;

/// One served scanner, as the status page needs it.
pub struct Entry {
    pub make_and_model: String,
    pub device_name: String,
    /// Where the scanner's own eSCL lives: `/eSCL` for the first, `/<uuid>` after it.
    pub path: String,
    /// The `pwg:Marker` word the same device reports in `ScannerStatus`. Passed through,
    /// not translated: it is protocol vocabulary, and the page and the XML must not disagree.
    pub state: String,
}

/// The page at `/eSCL` (and at `/`, on a box with no front end to serve there).
pub fn overview(entries: &[Entry], client: Option<&str>, lang: Lang) -> String {
    let devices = if entries.is_empty() {
        format!("<p>{}</p>", escape(&lang.t("status.none")))
    } else {
        let rows = entries
            .iter()
            .map(|entry| {
                format!(
                    "<li><a href=\"{}/ScannerCapabilities\">{}</a> \
                     <span class=\"state\">{}</span><br>\
                     <code>{}</code> &middot; <code>{}</code></li>",
                    escape(&entry.path),
                    escape(&entry.make_and_model),
                    escape(&entry.state),
                    escape(&entry.device_name),
                    format!("{}/ScanJobs", escape(&entry.path)),
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!("<ul class=\"devices\">{rows}</ul>")
    };
    // The front end is a directory of hashed build output, so the honest answer about a box
    // that has none is the path it looked at, not a 404 that sends somebody hunting.
    let front_end = match client {
        Some(_) => format!("<p><a href=\"/\">{}</a></p>", escape(&lang.t("status.page_at"))),
        None => escape(&lang.say(
            "status.no_front_end",
            &[("dir", crate::UI_DIR)],
        )),
    };
    format!(
        "<!DOCTYPE html>\n\
         <html lang=\"{code}\">\n<head>\n\
         <meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1.0\">\n\
         <title>{title}</title>\n<style>{CSS}</style>\n</head>\n\
         <body>\n<h1>{title}</h1>\n\
         <p class=\"other\"><a href=\"?{key}={other}\">{other_label}</a></p>\n\
         {front_end}\n<h2>{devices_label}</h2>\n{devices}\n</body>\n</html>\n",
        code = lang.code(),
        title = escape(&lang.t("status.title")),
        CSS = CSS,
        key = crate::i18n::KEY,
        other = lang.other().code(),
        other_label = escape(lang.other().label()),
        devices_label = escape(&lang.t("status.devices")),
    )
}

/// Deliberately not a stylesheet file: this is nine rules, and a compiled-in `.css` was
/// worth keeping only while the page it skinned was a scan form.
///
/// The dark half is a media query rather than a switch: the front end has a settings page to
/// carry a choice, and this page has one link and no script. Its colours are the front end's
/// dark theme (`ui/src/main.js`) so that walking from one to the other does not change box.
const CSS: &str = "body{margin:2rem auto;max-width:44rem;padding:0 1rem;\
font:15px/1.5 system-ui,sans-serif;color:#212121;background:#fafafa}\
h1{font-size:1.25rem;margin:0 0 .5rem}h2{font-size:1rem;margin:1.5rem 0 .5rem}\
a{color:#1a73e8;text-decoration:none}code{font-size:.85rem;color:#5f6368}\
.state{float:right;font-size:.85rem;color:#5f6368}ul.devices{list-style:none;padding:0}\
ul.devices li{border-bottom:1px solid #e0e0e0;padding:.5rem 0}\
.other{position:absolute;top:1rem;right:1rem;font-size:.85rem}\
@media(prefers-color-scheme:dark){body{color:#ececec;background:#121212}\
a{color:#90caf9}code,.state{color:#9e9e9e}\
ul.devices li{border-bottom-color:#333}}";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;

    fn entry() -> Entry {
        Entry {
            make_and_model: "EPSON L3210 Series".into(),
            device_name: "epsonscan2:L3210 Series:003:002".into(),
            path: "/eSCL".into(),
            state: "Idle".into(),
        }
    }

    /// The dark half is a media query, not a button, and its numbers are the front end's own
    /// theme: two pages of one product disagreeing about what dark looks like is worse than
    /// either of them, and this page has no settings to carry a choice in.
    #[test]
    fn the_page_follows_the_scheme_the_browser_already_has() {
        let html = overview(&[entry()], None, Lang::En);
        assert!(html.contains("@media(prefers-color-scheme:dark)"), "{html}");
        assert!(html.contains("background:#121212"), "the front end's dark surface");
        assert!(html.contains("a{color:#90caf9}"), "the front end's dark link");
        // Light first, dark as the override, so a browser that drops the query still gets a
        // readable page rather than white text on black with a light background.
        let light = html.find("#fafafa").expect("the light page is still there");
        let dark = html.find("prefers-color-scheme").expect("the dark block");
        assert!(light < dark, "{html}");
        assert!(!html.contains("<script"), "no script on the page the daemon writes");
    }
}
