//! Which language a page is answered in, and how a key becomes a word.
//!
//! The strings are data and they live in `locales/airsane.yml`, read by `rust_i18n` at
//! compile time and folded into the binary (`lib.rs` calls `i18n!`, with `fallback = "en"`).
//! Nothing is loaded at run time, so there is no locale directory to install on the box and
//! no failure mode where the daemon answers in the language of a file nobody copied.
//!
//! What is ours is the choice. Only the pages: `ScannerCapabilities`, `ScannerStatus`, the
//! `ScanSettings` ticket and every value in the selects are eSCL vocabulary that iOS and
//! sane-airscan parse literally, so nothing here touches them. Three kinds of string, and
//! they are treated differently on purpose:
//!
//! - Our own labels, buttons, and our own sentences about a failure — both locales.
//! - A value the device sent, like `Platen` or `image/jpeg` — passed through. Translating
//!   the text of an option would split the page away from the ticket it posts, which is the
//!   one property a translation must not cost the scan page.
//! - A backend's own words, the SANE reason inside an open failure — passed through, since
//!   we did not write it and cannot say what it says.
//!
//! There is no cookie and no session: the language rides on the URL (`?lang=zh-CN`), the
//! form's own `action` carries it across a POST, and a request with neither falls back to
//! the client's `Accept-Language`. A daemon that answers the LAN without a database has
//! nowhere to keep a preference, and the links are already there to carry it.
//!
//! The journal line a failure writes is the sentence the page was given, so a Chinese page
//! leaves a Chinese log line. The device name and the backend's words inside it stay as they
//! arrived, which is what gets grepped.

use crate::form::Form;
use crate::http::Request;

/// The query key that pins a language, and the field name a hand-built form would post.
pub const KEY: &str = "lang";

/// Which locale to answer from.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Lang {
    En,
    Zh,
}

impl Lang {
    /// The locale tag, for `<html lang>` and for `rust_i18n`. A real tag, so a browser can
    /// pick a hyphenation dictionary and a screen reader picks a voice.
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Zh => "zh-CN",
        }
    }

    /// How the switcher names this language. Always in the language itself: "中文" written
    /// out in English would be useless to the person who needs it.
    pub fn label(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::Zh => "中文",
        }
    }

    pub fn other(self) -> Lang {
        match self {
            Lang::En => Lang::Zh,
            Lang::Zh => Lang::En,
        }
    }

    /// One of our strings, in this language.
    pub fn t(self, key: &str) -> String {
        rust_i18n::t!(key, locale = self.code()).to_string()
    }

    /// ... with the `%{name}` slots filled.
    ///
    /// A slot no one fills stays visible rather than vanishing, so a key written into the
    /// wrong message shows up on the page instead of silently dropping the device's reason.
    pub fn say(self, key: &str, slots: &[(&str, &str)]) -> String {
        let names: Vec<&str> = slots.iter().map(|(name, _)| *name).collect();
        let values: Vec<String> = slots.iter().map(|(_, value)| value.to_string()).collect();
        rust_i18n::replace_patterns(&self.t(key), &names, &values)
    }

    /// What this request should be answered in: an explicit `?lang=` wins, then
    /// `Accept-Language` in the client's own order, then English.
    ///
    /// The query wins because it is a click on the switcher, and a click ignored on the way
    /// back from a scan would make the switcher look broken.
    pub fn negotiate(request: &Request) -> Lang {
        let query = request
            .uri
            .split_once('?')
            .map(|(_, rest)| rest)
            .unwrap_or_default();
        if let Some(tag) = Form::parse(query.as_bytes()).value(KEY) {
            if let Some(lang) = Lang::tag(tag) {
                return lang;
            }
        }
        // `accept_language::parse_with_quality` hands back the tags in the order the client
        // ranked them, which is the half of RFC 4647 worth getting right; mapping a tag onto
        // one of two tables is the part that is ours.
        for (tag, quality) in accept_language::parse_with_quality(
            request.header("accept-language").unwrap_or_default(),
        ) {
            // `q=0` is a refusal, not a preference.
            if quality <= 0.0 {
                continue;
            }
            if let Some(lang) = Lang::tag(&tag) {
                return lang;
            }
        }
        Lang::En
    }

    /// One language tag onto a table. Anything there are no words for — including `*` and
    /// anything malformed — is no answer at all.
    ///
    /// Every Chinese variant lands on Simplified, Traditional included: one box, one
    /// maintainer, and a page that is 90% the right language beats one that is 100% English.
    fn tag(value: &str) -> Option<Lang> {
        let tag = value.trim().to_ascii_lowercase();
        if tag == "zh" || tag.starts_with("zh-") {
            Some(Lang::Zh)
        } else if tag == "en" || tag.starts_with("en-") {
            Some(Lang::En)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Method;

    /// Every key the pages and the notes ask for. A new string is a line in
    /// `locales/airsane.yml` and a line here; the test below is what makes the second one
    /// non-optional, because a key `rust_i18n` cannot find falls back to English quietly.
    const KEYS: &[&str] = &[
        "ui.capabilities",
        "ui.status",
        "ui.settings",
        "ui.preview",
        "ui.device",
        "ui.uuid",
        "ui.not_offered",
        "ui.scan_download",
        "ui.preview_update",
        "ui.clear_preview",
        "ui.stop",
        "ui.switch_to",
        "ui.scanners",
        "ui.no_scanners",
        "ui.format",
        "ui.colour",
        "ui.colour_color",
        "ui.colour_gray",
        "ui.colour_mono",
        "ui.source_platen",
        "ui.source_feeder",
        "ui.feeding",
        "ui.paper",
        "ui.resolution",
        "ui.quality",
        "ui.quality_high",
        "ui.quality_mid",
        "ui.quality_low",
        "ui.region",
        "ui.top",
        "ui.left",
        "ui.width",
        "ui.height",
        "note.feeder_pdf",
        "note.no_adf",
        "msg.nothing_scanning",
        "msg.stopped",
        "msg.busy",
        "msg.unsupported",
        "msg.unopened",
        "msg.stale_name",
        "msg.no_page",
        "msg.no_sheet",
        "msg.still_working",
        "msg.stopped_answering",
        "msg.refused",
        "msg.redetect_now",
        "msg.redetect_off",
    ];

    /// The keys that are the same word in both languages, kept so the catalog stays the
    /// single place a label is written.
    const SHARED: &[&str] = &["ui.uuid"];

    fn request(uri: &str, accept: Option<&str>) -> Request {
        let mut request = Request::new(Method::Get, uri, Vec::new());
        if let Some(accept) = accept {
            request
                .headers
                .push(("accept-language".into(), accept.into()));
        }
        request
    }

    /// A missing translation is invisible from the outside: `rust_i18n` falls back to the
    /// `en` value and the page is half English halfway down. So both tables are compared
    /// here, and a Chinese value that is still ASCII is treated as the hole it is.
    #[test]
    fn every_key_is_said_in_both_languages() {
        for key in KEYS {
            let en = Lang::En.t(key);
            let zh = Lang::Zh.t(key);
            assert!(!en.is_empty() && en != *key, "{key} is not in the catalog");
            if SHARED.contains(key) {
                continue;
            }
            assert_ne!(en, zh, "{key} was never translated");
            assert!(zh.chars().any(|c| !c.is_ascii()), "{key}: {zh}");
        }
    }

    /// A parameterised sentence has to keep its slots in both languages, or the Chinese one
    /// loses the value it was written to carry.
    #[test]
    fn both_languages_take_the_same_slots() {
        for (key, slots) in [
            ("msg.unsupported", &["format"][..]),
            ("msg.unopened", &["why"][..]),
            ("msg.stale_name", &["why", "redetect"][..]),
            ("msg.stopped_answering", &["redetect"][..]),
            ("msg.redetect_off", &["flag"][..]),
        ] {
            for lang in [Lang::En, Lang::Zh] {
                let text = lang.t(key);
                for slot in slots {
                    let marker = format!("%{{{slot}}}");
                    assert!(text.contains(&marker), "{key} in {text}");
                }
            }
        }
    }

    #[test]
    fn a_slot_is_filled_and_an_unknown_one_stays_visible() {
        assert_eq!(
            Lang::En.say("msg.unopened", &[("why", "SANE error 9")]),
            "The scanner could not be opened: SANE error 9. Check the cable, then reload."
        );
        assert_eq!(
            Lang::Zh.say("msg.unopened", &[("why", "SANE error 9")]),
            "无法打开扫描仪：SANE error 9。检查连接线，然后重新加载。"
        );
        assert_eq!(
            Lang::En.say("msg.unopened", &[]),
            "The scanner could not be opened: %{why}. Check the cable, then reload.",
            "a key written into the wrong message is a visible bug, not a dropped reason"
        );
    }

    #[test]
    fn a_query_pins_the_language_and_beats_the_header() {
        assert_eq!(Lang::negotiate(&request("/eSCL", None)), Lang::En);
        assert_eq!(
            Lang::negotiate(&request("/eSCL?lang=zh-CN", None)),
            Lang::Zh,
            "zh-CN is what `code` writes, so `tag` has to read it back"
        );
        assert_eq!(Lang::negotiate(&request("/eSCL?lang=zh", None)), Lang::Zh);
        assert_eq!(Lang::negotiate(&request("/?lang=EN", Some("zh"))), Lang::En);
        assert_eq!(
            Lang::negotiate(&request("/?lang=%25zz", Some("zh"))),
            Lang::Zh,
            "an unreadable value is no value, not a refusal"
        );
        assert_eq!(
            Lang::negotiate(&request("/eSCL/?lang=zh-CN#top", None)),
            Lang::Zh
        );
    }

    #[test]
    fn a_header_is_read_in_the_clients_order() {
        assert_eq!(
            Lang::negotiate(&request("/eSCL", Some("zh-CN,zh;q=0.9,en;q=0.8"))),
            Lang::Zh
        );
        assert_eq!(
            Lang::negotiate(&request("/eSCL", Some("en-US,en;q=0.9,zh;q=0.8"))),
            Lang::En
        );
        // The ranking, not the spelling, decides: a client that weights English higher meant
        // it, even though Chinese came first.
        assert_eq!(
            Lang::negotiate(&request("/eSCL", Some("zh;q=0.5,en;q=0.9"))),
            Lang::En
        );
        assert_eq!(
            Lang::negotiate(&request("/eSCL", Some("zh;q=0,en;q=1"))),
            Lang::En,
            "q=0 is the client saying it does not want it"
        );
        assert_eq!(Lang::negotiate(&request("/eSCL", Some("de,fr;q=0.8"))), Lang::En);
        assert_eq!(Lang::negotiate(&request("/eSCL", Some(""))), Lang::En);
        assert_eq!(Lang::negotiate(&request("/eSCL", Some("*"))), Lang::En);
        assert_eq!(Lang::negotiate(&request("/eSCL", Some("ZH-cn"))), Lang::Zh);
        assert_eq!(Lang::negotiate(&request("/eSCL", Some("zh-Hant-TW"))), Lang::Zh);
    }
}
