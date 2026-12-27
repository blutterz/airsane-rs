//! The one page this daemon still writes itself.
//!
//! The scan form used to live here (`page.rs`, 953 lines, two askama templates, its own
//! stylesheet) on the theory that a browser needs a form and two buttons. The front end in
//! `ui/` answered that better, so the form became a second UI to keep in step with the first
//! — and one it could never catch up to, because batching, thumbnails and re-rendering a
//! preview are browser behaviour. What is left is the thing no client can answer for itself:
//! is the daemon up, what is on the USB, and where the front end was supposed to be.
//!
//! The dark half is a question the page cannot answer for itself, so it is asked three ways.
//! With nothing clicked the page follows the browser and `prefers-color-scheme` decides. A
//! click in the corner pins one half, and the pin is a cookie because a cookie is the only
//! thing a plain `<a>` can leave behind for a page that ships no JavaScript. The front end has
//! a settings page to keep this choice in; this page has one link and the request headers.
//!
//! Everything here is escaped with [`crate::xml::escape`]. Device names come out of the
//! backend, so they are input like any other, and the escaping that keeps XML honest keeps
//! HTML too — the five characters are a subset of what both need.

use crate::form::Form;
use crate::http::Request;
use crate::i18n::Lang;
use crate::xml::escape;

/// The query key a toggle click rides on, and the cookie that click leaves behind.
pub const THEME: &str = "theme";
pub const COOKIE: &str = "airsand-theme";

/// How long a pinned scheme is kept. The front end's own theme sits in `localStorage` with no
/// expiry, and a page that forgets a preference after a week reads as a broken toggle.
const KEEP: &str = "Path=/; Max-Age=31536000; SameSite=Lax";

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

/// Which colour scheme the page is drawn for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Theme {
    /// Let the browser decide, which is the answer when no click is behind the page.
    Auto,
    Light,
    Dark,
}

impl Theme {
    /// The word in the URL and in the cookie.
    fn word(self) -> &'static str {
        match self {
            Theme::Auto => "auto",
            Theme::Light => "light",
            Theme::Dark => "dark",
        }
    }

    /// `system` is the word the link says, `auto` the one worth bookmarking; either lands on
    /// the same answer, and anything else is not an instruction.
    fn parse(value: &str) -> Option<Theme> {
        match value.trim().to_ascii_lowercase().as_str() {
            "light" => Some(Theme::Light),
            "dark" => Some(Theme::Dark),
            "auto" | "system" => Some(Theme::Auto),
            _ => None,
        }
    }

    /// What the corner offers: this page never offers the scheme it is already in, so two
    /// links are enough — the other half, and the way back to the browser.
    fn offers(self) -> &'static [Theme] {
        match self {
            Theme::Auto => &[Theme::Dark, Theme::Light],
            Theme::Light => &[Theme::Dark, Theme::Auto],
            Theme::Dark => &[Theme::Light, Theme::Auto],
        }
    }

    fn label(self, lang: Lang) -> String {
        lang.t(match self {
            Theme::Auto => "status.theme.system",
            Theme::Light => "status.theme.light",
            Theme::Dark => "status.theme.dark",
        })
    }
}

/// The scheme this request is answered in, and the `Set-Cookie` line when its `?theme=` is a
/// command that has to be recorded before the page is drawn.
///
/// The query outranks the cookie because the query is the click happening now. An unreadable
/// value is no instruction at all: the cookie stands and nothing is written, so a typo in an
/// address bar cannot erase a preference.
pub fn decide(request: &Request) -> (Theme, Option<String>) {
    let query = request
        .uri
        .split_once('?')
        .map(|(_, rest)| rest)
        .unwrap_or_default();
    let Some(asked) = Form::parse(query.as_bytes())
        .value(THEME)
        .and_then(Theme::parse)
    else {
        return (stored(request), None);
    };
    let cookie = match asked {
        Theme::Auto => format!("{COOKIE}=; Path=/; Max-Age=0; SameSite=Lax"),
        asked => format!("{COOKIE}={}; {KEEP}", asked.word()),
    };
    (asked, Some(cookie))
}

/// The cookie the last click left, which is all of what this daemon remembers.
fn stored(request: &Request) -> Theme {
    request
        .header("cookie")
        .unwrap_or_default()
        .split(';')
        .filter_map(|pair| pair.split_once('='))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case(COOKIE))
        .and_then(|(_, value)| Theme::parse(value))
        .unwrap_or(Theme::Auto)
}

/// Where a toggle lands once the cookie is written: the same page with the command taken out
/// of the address bar, so what gets bookmarked is the preference rather than the click that
/// set it — a URL that still says `?theme=dark` outranks every later click.
pub fn retarget(uri: &str) -> String {
    let (path, query) = uri.split_once('?').unwrap_or((uri, ""));
    let kept = query
        .split('&')
        .filter(|pair| !pair.is_empty() && pair.split('=').next() != Some(THEME))
        .collect::<Vec<_>>()
        .join("&");
    if kept.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{kept}")
    }
}

/// The page at `/eSCL` (and at `/`, on a box with no front end to serve there).
pub fn overview(entries: &[Entry], client: Option<&str>, lang: Lang, theme: Theme) -> String {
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
         <title>{title}</title>\n<style>{css}</style>\n</head>\n\
         <body>\n<h1>{title}</h1>\n\
         <p class=\"other\">{switches}</p>\n\
         {front_end}\n<h2>{devices_label}</h2>\n{devices}\n</body>\n</html>\n",
        code = lang.code(),
        title = escape(&lang.t("status.title")),
        css = css(theme),
        switches = switcher(lang, theme),
        devices_label = escape(&lang.t("status.devices")),
    )
}

/// The corner: the language the page is not in, then the schemes it is not showing. Each
/// theme link carries the language too, because the language of this page rides on the URL and
/// a click about colour has no business dropping it. The theme needs no such carrying: it rides
/// on the cookie, so the language link can stay as short as it was.
fn switcher(lang: Lang, theme: Theme) -> String {
    let mut links = vec![format!(
        "<a href=\"?{key}={other}\">{other_label}</a>",
        key = crate::i18n::KEY,
        other = lang.other().code(),
        other_label = escape(lang.other().label()),
    )];
    links.extend(theme.offers().iter().map(|offered| {
        format!(
            "<a href=\"?{key}={code}&amp;{theme}={word}\">{label}</a>",
            key = crate::i18n::KEY,
            code = lang.code(),
            theme = THEME,
            word = offered.word(),
            label = escape(&offered.label(lang)),
        )
    }));
    links.join(" &middot; ")
}

/// Deliberately not a stylesheet file: these are nine rules and four, and a compiled-in `.css`
/// was worth keeping only while the page it skinned was a scan form.
///
/// The dark half is a rule-set of its own rather than lines folded into the light ones: a
/// pinned scheme has to apply it *without* the media query, and the only way a later rule wins
/// in CSS is by coming later. So the page is always the light rules, and the dark rules are
/// appended — inside `@media` when the browser decides, bare when somebody clicked.
///
/// Its colours are the front end's dark theme (`ui/src/main.js`) so that walking from one page
/// to the other does not change box.
const LIGHT: &str = "body{margin:2rem auto;max-width:44rem;padding:0 1rem;\
font:15px/1.5 system-ui,sans-serif;color:#212121;background:#fafafa}\
h1{font-size:1.25rem;margin:0 0 .5rem}h2{font-size:1rem;margin:1.5rem 0 .5rem}\
a{color:#1a73e8;text-decoration:none}code{font-size:.85rem;color:#5f6368}\
.state{float:right;font-size:.85rem;color:#5f6368}ul.devices{list-style:none;padding:0}\
ul.devices li{border-bottom:1px solid #e0e0e0;padding:.5rem 0}\
.other{position:absolute;top:1rem;right:1rem;font-size:.85rem}";

/// The front end's dark theme: `#121212` surface, `#90caf9` link (its own comment says the
/// browser default blue is unreadable on that surface), `#ececec` text, `#9e9e9e` secondary.
const DARK: &str = "body{color:#ececec;background:#121212}\
a{color:#90caf9}code,.state{color:#9e9e9e}\
ul.devices li{border-bottom-color:#333}";

fn css(theme: Theme) -> String {
    match theme {
        // The light rules alone: a browser on a dark scheme is overruled by its own click.
        Theme::Light => LIGHT.to_string(),
        Theme::Dark => format!("{LIGHT}{DARK}"),
        Theme::Auto => format!("{LIGHT}@media(prefers-color-scheme:dark){{{DARK}}}"),
    }
}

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

    fn page(theme: Theme) -> String {
        overview(&[entry()], None, Lang::En, theme)
    }

    /// With nothing clicked the dark half is a media query and not a button, and its numbers
    /// are the front end's own theme: two pages of one product disagreeing about what dark
    /// looks like is worse than either of them.
    #[test]
    fn the_page_follows_the_scheme_the_browser_already_has() {
        let html = page(Theme::Auto);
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

    /// A pinned scheme is the same rules with the query taken away. The order is the whole
    /// mechanism — a later rule of the same specificity is how CSS decides — so both halves
    /// being present is not enough, dark has to come last.
    #[test]
    fn a_pinned_scheme_overrules_the_browser_without_asking_it() {
        let dark = page(Theme::Dark);
        assert!(!dark.contains("prefers-color-scheme"), "{dark}");
        let light = dark.find("#fafafa").expect("the light rules stay underneath");
        let override_at = dark
            .find("background:#121212")
            .expect("and the dark ones follow them");
        assert!(light < override_at, "{dark}");

        let light = page(Theme::Light);
        assert!(!light.contains("prefers-color-scheme"), "{light}");
        assert!(!light.contains("#121212"), "a page pinned light carries no dark rules");
        assert!(light.contains("background:#fafafa"));
    }

    /// Two links, never the one the page is already in, and the scheme one keeps the language
    /// the other click pinned — `lang` rides on the URL, so a link that dropped it would answer
    /// the next page in `Accept-Language`.
    #[test]
    fn the_corner_offers_the_scheme_the_page_is_not_showing() {
        let html = page(Theme::Auto);
        assert!(html.contains("?lang=en&amp;theme=dark"), "{html}");
        assert!(html.contains("?lang=en&amp;theme=light"), "{html}");
        assert!(!html.contains("theme=auto"), "already following the browser");

        let html = page(Theme::Dark);
        assert!(html.contains("?lang=en&amp;theme=light"), "{html}");
        assert!(html.contains("?lang=en&amp;theme=auto"), "{html}");
        assert!(!html.contains("theme=dark"), "{html}");
        assert!(html.contains("?lang=zh-CN"), "the language link is still one click");
    }

    #[test]
    fn a_click_is_recorded_before_the_page_is_drawn() {
        let (theme, cookie) = decide(&request("/eSCL?theme=dark"));
        assert_eq!(theme, Theme::Dark);
        let cookie = cookie.expect("a click that changes nothing is not worth a redirect");
        assert!(cookie.starts_with("airsand-theme=dark;"), "{cookie}");
        assert!(cookie.contains("Path=/"), "the page is at / and at /eSCL");
        assert!(!cookie.contains("HttpOnly"), "no secret rides a colour choice");

        // Back to the browser's answer means the cookie goes, not that it says `auto`: the
        // header stays out of every later request rather than being read and discarded.
        let (theme, cookie) = decide(&request("/?theme=system"));
        assert_eq!(theme, Theme::Auto);
        let cookie = cookie.expect("clearing a preference is still a write");
        assert!(cookie.starts_with("airsand-theme=;"), "{cookie}");
        assert!(cookie.contains("Max-Age=0"), "{cookie}");
    }

    /// The cookie is what the next page reads, and a value that is not a scheme is not a
    /// reason to change the page or to write anything.
    #[test]
    fn the_cookie_outranks_the_browser_and_a_stray_value_does_not() {
        let mut held = request("/eSCL");
        held.headers
            .push(("cookie".into(), format!("other=1; {COOKIE}=light")));
        assert_eq!(decide(&held), (Theme::Light, None));

        assert_eq!(decide(&request("/eSCL?theme=bogus")), (Theme::Auto, None));
        assert_eq!(decide(&request("/eSCL")), (Theme::Auto, None));

        // The click outranks the cookie because the click is the request happening now.
        let mut again = held;
        again.uri = "/eSCL?theme=dark".into();
        let (theme, cookie) = decide(&again);
        assert_eq!(theme, Theme::Dark, "the held cookie says light");
        assert!(cookie.is_some(), "and has to be rewritten");
    }

    /// Stripping the command out of the address bar is the difference between a bookmark that
    /// says "I like dark" and one that outranks every later click on that page.
    #[test]
    fn the_redirect_keeps_the_page_and_drops_the_command() {
        assert_eq!(retarget("/eSCL?theme=dark"), "/eSCL");
        assert_eq!(retarget("/eSCL?lang=zh-CN&theme=dark"), "/eSCL?lang=zh-CN");
        assert_eq!(retarget("/?theme=auto&lang=zh-CN"), "/?lang=zh-CN");
        assert_eq!(retarget("/eSCL"), "/eSCL");
        // Only the command is dropped; a value the page does not read stays where it was.
        assert_eq!(retarget("/eSCL?theme=x&y=1"), "/eSCL?y=1");
    }

    fn request(uri: &str) -> Request {
        Request::new(crate::http::Method::Get, uri, Vec::new())
    }
}
