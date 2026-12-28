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
//!
//! The log lines are input of the same order, and it matters more here: a backend's reason is
//! free text, and a refusal line carries an address somebody else chose. `<pre>` fixes the
//! typography of what goes inside it and nothing else — a `<script>` tag in a `<pre>` is still
//! a script. So every line is escaped on the way in, and the one number printed beside a line,
//! the repeat count, comes from a `u32` this file formatted rather than from the line's text.
//!
//! The two pages share a document shell ([`shell`]) and a colour question. They do not share a
//! set of facts: `overview` is what the daemon can see about the USB, and `log` adds what it
//! can see about itself — which is assembled by `server.rs` into owned strings, because this
//! module has never met a `Server` and the seven tests below feed it literals.

use airsane_log::Line;
use crate::form::Form;
use crate::http::Request;
use crate::i18n::Lang;
use crate::xml::escape;

/// The query key a toggle click rides on, and the cookie that click leaves behind.
pub const THEME: &str = "theme";
pub const COOKIE: &str = "airsand-theme";

/// How many lines the index page prints. "Is it up, and what is on the USB" is the question
/// that page answers, and a page that scrolls for two screens before it gets there answers
/// neither.
pub const ON_PAGE: usize = 8;

/// How many `/log` prints when the URL does not say. Enough to span a re-detection, short
/// enough to read on a phone without a query string.
pub const DEFAULT_LINES: usize = 200;

/// The query key that asks for a different count.
const LINES_KEY: &str = "lines";

/// What the daemon says about itself, as strings it already owns.
///
/// Owned, and built by `server.rs`, so that this module stays a renderer: it is the only way
/// the page and `/api/v1/system` can be *shown* to agree rather than promised to. The labels
/// are keys, not text, because the page they land on is the one the reader chose.
pub struct Facts {
    /// `(label key, value)`, in the order the page prints them.
    pub rows: Vec<(&'static str, String)>,
    /// The same four checks `/api/v1/context` reports, with the message each one carries.
    pub checks: Vec<(bool, String)>,
    /// Lines the ring holds right now, and lines it has thrown away for want of room.
    pub held: usize,
    pub dropped: u64,
}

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

/// The status page, at `/status` — and at `/eSCL` for whoever reaches it through a scanner's
/// mount, and at `/` on a box with no front end to serve there.
pub fn overview(
    entries: &[Entry],
    client: Option<&str>,
    lang: Lang,
    theme: Theme,
    lines: &[Line],
    facts: &Facts,
) -> String {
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
    // The index offers the whole buffer rather than printing it: eight lines is what a person
    // needs to see that the daemon is talking, and `/log` is one click for the rest.
    let nav = format!(
        "<p class=\"lognav\"><a href=\"/log\">{}</a></p>",
        escape(&lang.t("status.log.more"))
    );
    let body = format!(
        "{front_end}\n<h2>{devices_label}</h2>\n{devices}\n{activity}\n{about}",
        devices_label = escape(&lang.t("status.devices")),
        activity = activity(lines, lang, facts, nav),
        about = about(facts, lang),
    );
    shell(lang, theme, &lang.t("status.title"), &body)
}

/// The log page: the same two blocks, with more lines and the links that re-read them.
///
/// `wanted` is what the URL asked for, echoed back into the refresh link — a page that
/// re-reads a different count than it was asked for would look like the count was ignored.
pub fn log(lang: Lang, theme: Theme, lines: &[Line], wanted: usize, facts: &Facts) -> String {
    let mut links = vec![format!(
        "<a href=\"/log?{key}={wanted}\">{refresh}</a>",
        key = LINES_KEY,
        wanted = wanted,
        refresh = escape(&lang.t("status.log.refresh"))
    )];
    if wanted < airsane_log::LINES {
        links.push(format!(
            "<a href=\"/log?{key}={all}\">{more}</a>",
            key = LINES_KEY,
            all = airsane_log::LINES,
            more = escape(&lang.t("status.log.more"))
        ));
    }
    links.push(format!(
        // Not `/`: with the front end installed `/` is the scan page, and the label promises
        // the status page. `/status` is the daemon's own bare route, for both pages.
        "<a href=\"/status\">{}</a>",
        escape(&lang.t("status.log.back"))
    ));
    let nav = format!(
        "<p class=\"lognav\">{}</p>",
        links.join(" &middot; ")
    );
    let body = format!(
        "{activity}\n{about}",
        activity = activity(lines, lang, facts, nav),
        about = about(facts, lang),
    );
    shell(lang, theme, &lang.t("status.log.title"), &body)
}

/// The head, the corner, and the body between them — the part of the document neither page
/// has any business deciding twice.
fn shell(lang: Lang, theme: Theme, title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n\
         <html lang=\"{code}\">\n<head>\n\
         <meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1.0\">\n\
         <title>{title}</title>\n<style>{css}</style>\n</head>\n\
         <body>\n<h1>{title}</h1>\n\
         <p class=\"other\">{switches}</p>\n\
         {body}</body>\n</html>\n",
        code = lang.code(),
        title = escape(title),
        css = css(theme),
        switches = switcher(lang, theme),
    )
}

/// One block of kept lines, oldest first as they read in the journal, with the honesty
/// clauses around it: what this buffer is, what it is not, and how much it forgot.
fn activity(lines: &[Line], lang: Lang, facts: &Facts, nav: String) -> String {
    // Read once for the page: `offset` opens `/etc/localtime`, and stamping 512 lines was
    // never going to need 512 reads of the same zone file.
    let zone = crate::spool::offset();
    let rows = lines
        .iter()
        .map(|line| {
            // The count is ours, formatted out of a `u32`; the line next to it is not.
            let count = if line.repeats > 0 {
                format!(" ×{}", line.repeats)
            } else {
                String::new()
            };
            format!(
                "[{}] {}{count}",
                crate::spool::clock(&line.at, zone),
                escape(line.as_str())
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    // An empty buffer is a sentence, not a box. On a daemon that has just been restarted it is
    // the truest thing on the page, and an empty `<pre>` reads as a page that failed to fill.
    let block = if lines.is_empty() {
        format!("<p>{}</p>", escape(&lang.t("status.log.none")))
    } else {
        format!("<pre class=\"log\">{rows}</pre>")
    };
    let shown = lines.len().to_string();
    let held = facts.held.to_string();
    let dropped = facts.dropped.to_string();
    // No count above a block that says there is nothing to count: `0 of 2` beside "nothing to
    // say" would be two answers to the same question, and only one of them is readable.
    let meta = if lines.is_empty() {
        String::new()
    } else {
        let count = lang.say("status.log.held", &[("shown", &shown), ("held", &held)]);
        let forgot = if facts.dropped == 0 {
            String::new()
        } else {
            format!(" {}", lang.say("status.log.dropped", &[("n", &dropped)]))
        };
        format!(
            "<p class=\"logmeta\">{}{}</p>\n",
            escape(&count),
            escape(&forgot)
        )
    };
    let n = airsane_log::LINES.to_string();
    let bytes = airsane_log::BYTES.to_string();
    format!(
        "<h2>{title}</h2>\n\
         {meta}\
         {block}\n\
         <p class=\"lognote\">{where_words}</p>\n\
         {nav}",
        title = escape(&lang.t("status.log")),
        where_words = escape(&format!(
            "{} {}",
            lang.say("status.log.where", &[("n", &n), ("bytes", &bytes)]),
            lang.t("status.log.words")
        )),
        nav = nav,
    )
}

/// The facts, as a definition list, and the four checks underneath it.
fn about(facts: &Facts, lang: Lang) -> String {
    let rows = facts
        .rows
        .iter()
        .map(|(key, value)| {
            format!(
                "<dt>{}</dt><dd>{}</dd>",
                escape(&lang.t(key)),
                escape(value)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let checks = facts
        .checks
        .iter()
        .map(|(ok, message)| {
            // The `success` the API carries becomes a colour here and nothing else: the message
            // already says what happened, and a page that only marks the failures leaves the
            // four passing lines readable as the four passing lines they are.
            let mark = if *ok { String::new() } else { " class=\"bad\"".into() };
            format!("<li{mark}>{}</li>", escape(message))
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "<h2>{title}</h2>\n<dl class=\"facts\">{rows}</dl>\n<ul class=\"checks\">{checks}</ul>",
        title = escape(&lang.t("status.about")),
    )
}

/// How many lines `/log` was asked for.
///
/// A hand-typed number in an address bar is not an error worth a page of its own, so anything
/// unreadable, zero, or absent reads as the default; the cap is the buffer's own, because
/// asking for more than is kept cannot make more appear.
pub fn wanted(request: &Request) -> usize {
    let query = request
        .uri
        .split_once('?')
        .map(|(_, rest)| rest)
        .unwrap_or_default();
    Form::parse(query.as_bytes())
        .value(LINES_KEY)
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|asked| *asked > 0)
        .unwrap_or(DEFAULT_LINES)
        .min(airsane_log::LINES)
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
.other{position:absolute;top:1rem;right:1rem;font-size:.85rem}\
pre.log{margin:.5rem 0;padding:.75rem;background:#fff;border:1px solid #e0e0e0;border-radius:4px;\
font:12px/1.4 ui-monospace,SFMono-Regular,Menlo,monospace;white-space:pre-wrap;word-break:break-word}\
.logmeta,.lognote,.facts dt,ul.checks{font-size:.85rem;color:#5f6368}\
.lognote{margin-bottom:0}\
.facts{display:grid;grid-template-columns:max-content 1fr;gap:.1rem .75rem;font-size:.9rem;\
margin:.5rem 0}\
.facts dd{margin:0;word-break:break-word}\
ul.checks{margin:.5rem 0;padding-left:1.2rem;overflow-wrap:anywhere}\
ul.checks li.bad{color:#d93025}";

/// The front end's dark theme: `#121212` surface, `#90caf9` link (its own comment says the
/// browser default blue is unreadable on that surface), `#ececec` text, `#9e9e9e` secondary.
///
/// `pre.log` is a lighter surface than the page rather than a darker one, because that is what
/// a terminal is: the block is the machine's text, and it is meant to read as an inset.
const DARK: &str = "body{color:#ececec;background:#121212}\
a{color:#90caf9}code,.state{color:#9e9e9e}\
ul.devices li{border-bottom-color:#333}\
pre.log{background:#1e1e1e;border-color:#333}\
.logmeta,.lognote,.facts dt,ul.checks{color:#9e9e9e}\
ul.checks li.bad{color:#f28b82}";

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
    use std::time::{Duration, SystemTime};

    fn entry() -> Entry {
        Entry {
            make_and_model: "EPSON L3210 Series".into(),
            device_name: "epsonscan2:L3210 Series:003:002".into(),
            path: "/eSCL".into(),
            state: "Idle".into(),
        }
    }

    /// The two facts a page is checked against, in the shape `server.rs::facts` hands them over.
    fn facts() -> Facts {
        Facts {
            rows: vec![
                ("status.fact.version", "airsand 0.2.1".into()),
                ("status.fact.spool", "30 · 6.1 MB".into()),
            ],
            checks: vec![
                (true, "Found /usr/bin/airsand".into()),
                (false, "OCR is not offered".into()),
            ],
            held: 2,
            dropped: 0,
        }
    }

    fn line(text: &str, repeats: u32) -> Line {
        Line {
            at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            text: text.into(),
            repeats,
        }
    }

    fn page(theme: Theme) -> String {
        overview(
            &[entry()],
            None,
            Lang::En,
            theme,
            &[line("airsand: 1 scanner(s) on :8090 under /", 0)],
            &facts(),
        )
    }

    fn log_page(wanted: usize) -> String {
        let lines = [
            line("airsand: 192.168.1.36: deleted page.jpg (448333 B) from the spool", 0),
            line("airsand: epsonscan2:L3210 Series: leaving after 30s", 4),
        ];
        log(Lang::En, Theme::Auto, &lines, wanted, &facts())
    }

    /// The page and the API read the same strings, so the page prints them verbatim — which is
    /// the whole argument for `Facts` being owned text assembled once, in `server.rs`.
    #[test]
    fn the_page_says_the_thing_the_json_already_said() {
        let html = page(Theme::Auto);
        assert!(html.contains("airsand 0.2.1"), "{html}");
        assert!(html.contains("30 · 6.1 MB"), "the spool total: {html}");
        assert!(html.contains("Found /usr/bin/airsand"), "and the probe's own words");
        assert!(
            html.contains("<li>Found /usr/bin/airsand</li>"),
            "a check that passed is not dressed up: {html}"
        );
        assert!(
            html.contains("<li class=\"bad\">OCR is not offered</li>"),
            "and the one that did not is: {html}"
        );
        assert!(html.contains("About this service"), "{html}");
    }

    /// A log line is input. `<pre>` decides typography and nothing else, so a script tag inside
    /// it is still a script tag, and a refusal line carries an address somebody else chose.
    #[test]
    fn a_log_line_is_escaped_like_any_other_input() {
        let mut facts = facts();
        facts.rows.clear();
        facts.checks.clear();
        let html = overview(
            &[],
            None,
            Lang::En,
            Theme::Auto,
            &[line("<img src=x onerror=alert(1)> \"&\"", 0)],
            &facts,
        );
        assert!(html.contains("&lt;img"), "{html}");
        assert!(!html.contains("<img"), "no tag survives from a line: {html}");
        assert!(html.contains("&quot;&amp;&quot;"), "quotes and ampersands too");
        // What escaping buys is that the words stay words: `onerror=` is still printed, as
        // evidence of what the line said, and it is inert because the tag around it never was.
        assert!(html.contains("onerror=alert(1)&gt;"), "{html}");
        assert!(!html.contains("<script"), "{html}");
    }

    /// The repeat count is the one number printed beside a line, and it comes from a `u32` this
    /// file formatted — never from the text, which is why a line that says `×9` inside itself
    /// cannot fake a count the ring never made.
    #[test]
    fn a_flood_reads_as_one_line_with_a_count() {
        let html = log_page(200);
        assert!(html.contains("leaving after 30s ×4"), "{html}");
        assert!(!html.contains("×4×"), "one count per line, not two");
    }

    /// An empty buffer is the truest thing on a daemon restarted a minute ago, and a blank
    /// `<pre>` would read as a page that failed to fill rather than a machine that has not
    /// spoken.
    #[test]
    fn an_empty_buffer_is_a_sentence_rather_than_an_empty_box() {
        let html = overview(&[], None, Lang::En, Theme::Auto, &[], &facts());
        assert!(html.contains("nothing to say since it started"), "{html}");
        assert!(!html.contains("<pre"), "no box with nothing in it: {html}");
        assert!(!html.contains("class=\"logmeta\""), "no count of an empty list: {html}");
    }

    /// Forgetting is not the same as hiding: the number of lines the caps evicted is said, and
    /// only when it is not zero.
    #[test]
    fn a_full_ring_says_how_much_it_threw_away() {
        let mut facts = facts();
        facts.held = 512;
        facts.dropped = 88;
        let html = overview(
            &[],
            None,
            Lang::En,
            Theme::Auto,
            &[line("airsand: ready", 0)],
            &facts,
        );
        assert!(html.contains("The newest 1 of 512 kept"), "{html}");
        assert!(html.contains("88 older lines no longer fit"), "{html}");
        assert!(
            !page(Theme::Auto).contains("no longer fit"),
            "and the clause stays out when nothing was dropped"
        );
    }

    /// Both caps are the page's claim about what it holds, so they are printed, and the mixed
    /// language of the list is explained rather than apologized for — those lines are the
    /// sentences the journal carries, and this daemon has no business rewriting them.
    #[test]
    fn the_page_names_its_own_limits_and_its_own_language() {
        let html = log_page(200);
        assert!(html.contains("512 lines"), "{html}");
        assert!(html.contains("65536 bytes"), "{html}");
        assert!(html.contains("only the journal"), "a child's lines are not here");
        assert!(html.contains("mixed on purpose"), "{html}");
        assert!(html.contains("href=\"/log?lines=512\""), "and a way to ask for all");
        assert!(html.contains("href=\"/status\""), "and a way back");
    }

    #[test]
    fn the_index_page_links_the_log_it_barely_shows() {
        let html = page(Theme::Auto);
        assert!(html.contains("Recent activity"), "{html}");
        assert!(html.contains("href=\"/log\""), "{html}");
        assert!(html.contains("Full log"), "{html}");
    }

    /// A number nobody can read is not a refusal: the default is given, and the cap is the
    /// buffer's own, because asking for more than is kept cannot make more appear.
    #[test]
    fn a_line_count_is_read_leniently_and_capped_hard() {
        assert_eq!(wanted(&request("/log")), DEFAULT_LINES);
        assert_eq!(wanted(&request("/log?lines=42")), 42);
        assert_eq!(wanted(&request("/log?lines=%207")), 7);
        assert_eq!(wanted(&request("/log?lines=0")), DEFAULT_LINES);
        assert_eq!(wanted(&request("/log?lines=many")), DEFAULT_LINES);
        assert_eq!(wanted(&request("/log?lines=-4")), DEFAULT_LINES);
        assert_eq!(wanted(&request("/log?lines=99999")), airsane_log::LINES);
        assert_eq!(wanted(&request("/log?theme=dark&lines=9")), 9);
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
        // ... including the line count, so a bookmark taken from `/log` keeps asking for the
        // same depth it was showing when the click happened.
        assert_eq!(retarget("/log?lines=400&theme=dark"), "/log?lines=400");
    }

    fn request(uri: &str) -> Request {
        Request::new(crate::http::Method::Get, uri, Vec::new())
    }
}
