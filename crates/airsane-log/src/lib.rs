//! The second sink.
//!
//! stderr is the journal and stays the journal — that is a design decision, not an accident,
//! and `crates/airsane-sane/src/worker.rs` says the reason where the reason bites. What was
//! missing is a way to ask the running daemon what it actually said, from a browser, on a box
//! reached from a phone standing next to a printer. So every line the daemon writes to stderr
//! is also kept here, in the last few dozen kilobytes of it.
//!
//! Nothing here replaces the journal and nothing here pretends to be complete. A child process
//! is a separate process: what it prints reaches its inherited stderr, and only journald sees
//! both. That is why the page that reads this says so out loud rather than showing a short list
//! and letting a person conclude the scanner was quiet.
//!
//! Bounded twice on purpose. `BYTES` is the cap that protects the box — 931 MB of RAM, and a
//! daemon whose measured RSS was 5,136 kB before this existed. `LINES` is the cap that protects
//! the page, because 512 lines of a refusal that names a URL is already more than anybody reads
//! on a phone.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// How many lines are held. Sized for the page, not for the journal.
pub const LINES: usize = 512;

/// How much text is held. The cap that actually binds, and the one the memory argument rests on.
pub const BYTES: usize = 64 * 1024;

/// One line longer than this is clipped, not dropped. A backend's reason is worth its first
/// half-kilobyte and no more, and the difference matters: a dropped line leaves a hole in the
/// story, a clipped one leaves the sentence.
pub const LINE_BYTES: usize = 512;

/// The prefix every line of this daemon already carries, spelled once here rather than
/// a hundred and forty-nine times at the call sites.
pub const PREFIX: &str = "airsand: ";

/// One kept line. `at` is when it arrived, and is moved forward when the same text arrives again
/// so that a flood reads as one line at the time it last happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub at: SystemTime,
    pub text: String,
    /// Times this text was the newest line already, counted rather than repeated: a refused
    /// peer writes one line per accepted socket, before any request is read.
    pub repeats: u32,
}

/// What the ring holds, for the sentence the page prints above it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// Lines kept, oldest first in the ring.
    pub held: usize,
    /// Bytes of text in those lines.
    pub bytes: usize,
    /// Lines this process forgot because of a cap. Never confused with `repeats`: one is the
    /// cap talking, the other is a client misbehaving.
    pub dropped: u64,
}

/// The buffer itself. Public so the tests can drive their own rather than fight over a global,
/// which is the one reason `record` is a function over an instance rather than a method.
#[derive(Default)]
pub struct Ring {
    lines: VecDeque<Line>,
    bytes: usize,
    dropped: u64,
}

impl Ring {
    pub fn new() -> Ring {
        Ring::default()
    }

    /// Keep one finished line. Clipped to `LINE_BYTES` on a character boundary, collapsed into
    /// the line before it when the text is identical, and evicted from the front until both caps
    /// hold again.
    pub fn push(&mut self, text: &str, at: SystemTime) {
        let text = clean(text);
        if let Some(last) = self.lines.back_mut() {
            if last.text == text {
                last.repeats = last.repeats.saturating_add(1);
                last.at = at;
                return;
            }
        }
        self.bytes += text.len();
        self.lines.push_back(Line {
            at,
            text,
            repeats: 0,
        });
        while self.lines.len() > LINES || self.bytes > BYTES {
            match self.lines.pop_front() {
                Some(old) => {
                    self.bytes -= old.text.len();
                    self.dropped += 1;
                }
                None => break,
            }
        }
    }

    /// The newest `n` lines, oldest first — the order they appear in the journal.
    pub fn tail(&self, n: usize) -> Vec<Line> {
        let skip = self.lines.len().saturating_sub(n);
        self.lines.iter().skip(skip).cloned().collect()
    }

    pub fn state(&self) -> State {
        State {
            held: self.lines.len(),
            bytes: self.bytes,
            dropped: self.dropped,
        }
    }
}

impl Line {
    /// The text as it was kept — clipped and sanitized, which is what the page prints.
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

static RING: OnceLock<Mutex<Ring>> = OnceLock::new();
/// Both clocks of one moment: `Instant` for the uptime, `SystemTime` for the wall clock the
/// page prints beside it.
static START: OnceLock<(Instant, SystemTime)> = OnceLock::new();

fn shared() -> &'static Mutex<Ring> {
    RING.get_or_init(|| Mutex::new(Ring::new()))
}

fn start() -> (Instant, SystemTime) {
    *START.get_or_init(|| (Instant::now(), SystemTime::now()))
}

/// Anchor the two clocks to now, so they are this process's age rather than the age of whoever
/// last opened a page. A daemon that runs for a week before anybody looks would otherwise report
/// one second of uptime. The anchor is taken once: a second call keeps the first moment.
pub fn mark_start() {
    start();
}

/// How long this process has been up. `Duration::ZERO` on a box whose clock went backwards.
pub fn uptime() -> Duration {
    start().0.elapsed()
}

/// When this process started, on the wall clock. The moment `mark_start` was first reached — which
/// in the daemon is the first statement of `main`, so the answer is the process's own start rather
/// than the time somebody first opened a page.
pub fn started_at() -> SystemTime {
    start().1
}

/// Record one line in the ring this process shares.
///
/// **Never panics, never does I/O, and calls nothing while holding the lock.** That last part is
/// not style: it is what allows a panic hook to log here (`airsand` installs one) without the
/// hook being reachable while the ring is held, and a hook that blocks on a lock its own unwinding
/// thread holds is an `abort()` instead of a report. The critical section is a compare, a
/// `push_back`, and a `pop_front` loop over `VecDeque` — no user code anywhere inside it.
///
/// The lock is taken the way the rest of this workspace takes one, recovering from a poisoned
/// mutex rather than panicking on it: the log is the last thing that should be able to take the
/// daemon down, and a daemon that is down has no log at all.
pub fn record(text: &str) {
    let at = SystemTime::now();
    let mut ring = shared().lock().unwrap_or_else(|e| e.into_inner());
    ring.push(text, at);
}

/// The newest `n` lines of what this process wrote.
pub fn tail(n: usize) -> Vec<Line> {
    let ring = shared().lock().unwrap_or_else(|e| e.into_inner());
    ring.tail(n)
}

pub fn state() -> State {
    let ring = shared().lock().unwrap_or_else(|e| e.into_inner());
    ring.state()
}

/// One line to stderr and into the ring, byte for byte the line that `eprintln!` writes today:
/// `logln!("{peer}: {reason}")` produces exactly `eprintln!("airsand: {peer}: {reason}")`.
///
/// The double `format!` is the price of keeping one string rather than building the prefix twice,
/// on a call path that runs when something is worth telling an operator. Nothing here formats a
/// row of a scan. The literal below is `PREFIX` spelled as a literal because `concat!` will not
/// read a `const`; the test that round-trips the macro is what keeps the two the same.
#[macro_export]
macro_rules! logln {
    ($($arg:tt)*) => {{
        let line = ::std::format!("airsand: {}", ::std::format_args!($($arg)*));
        ::std::eprintln!("{line}");
        $crate::record(&line);
    }};
}

/// What a panic carried, as one line: after the unwind that text exists nowhere else, and it is
/// the whole of what a person reading either the journal or the page has to go on.
///
/// A payload is not one type. `panic!("literal")` hands over a `&'static str`, a formatted
/// `panic!("{x}")` a `String`, and an `unwrap()` on none of the above something with nothing to
/// say — so all three get a branch, and the last one says so rather than coming out empty.
///
/// A caller holding a `catch_unwind` payload must pass `&*payload`, not `&payload`: a `Box` is
/// itself `'static`, so `&payload` satisfies this parameter by describing the box, and every
/// downcast below misses. That is how a real index-out-of-bounds came out as "a panic that carried
/// no message" the first time this ran, in `airsane-escl`'s response-body catch.
pub fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&'static str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a panic that carried no message".to_string()
    }
}

/// Kept-copy sanitation: C0 control characters out, tabs and newlines in, then the length clip.
///
/// Only what goes *into the ring* is filtered. `eprintln!` still writes every byte, because
/// stderr is the journal and a backend's escape sequences are evidence worth having. This is not
/// a claim that the printable remainder is innocent — the printable part of an ANSI sequence
/// survives as the text `[31m` — it is the smaller promise that a control byte cannot reach a
/// browser and do something invisible. The characters that would actually make a page lie, `<`,
/// `>` and `&`, are handled where the page is drawn (`status.rs`), because a person reading the
/// journal needs to see them.
fn clean(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|c| !c.is_control() || *c == '\t' || *c == '\n')
        .collect();
    if kept.len() <= LINE_BYTES {
        return kept;
    }
    // Walk back to a character boundary rather than cut through one: the lines most likely to be
    // long are the ones carrying CJK, where a byte cut lands mid-character.
    let mut cut = LINE_BYTES - '…'.len_utf8();
    while !kept.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut clipped = kept[..cut].to_string();
    clipped.push('…');
    clipped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(offset: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + offset)
    }

    /// `n` bytes of `x`, so a byte cap can be tested without inventing a line builder.
    fn of(len: usize) -> String {
        "x".repeat(len)
    }

    #[test]
    fn the_line_cap_holds_and_says_how_many_it_forgot() {
        let mut ring = Ring::new();
        for n in 0..LINES + 10 {
            ring.push(&format!("line {n}"), at(n as u64));
        }
        let state = ring.state();
        assert_eq!(state.held, LINES);
        assert_eq!(state.dropped, 10);
        let tail = ring.tail(2);
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[1].text, format!("line {}", LINES + 9));
    }

    #[test]
    fn the_byte_cap_binds_before_the_line_cap() {
        let mut ring = Ring::new();
        // 200 lines of 500 bytes is 100 kB, twice what the ring is allowed to hold.
        for n in 0..200 {
            ring.push(&format!("{n}{}", of(499)), at(n as u64));
        }
        let state = ring.state();
        assert!(state.bytes <= BYTES, "{}", state.bytes);
        assert!(state.held < LINES, "bytes should have been the reason: {state:?}");
        assert!(state.dropped > 0);
    }

    #[test]
    fn a_long_line_is_clipped_not_dropped() {
        let mut ring = Ring::new();
        ring.push(&of(4 * 1024), at(1));
        let state = ring.state();
        assert_eq!(state.held, 1);
        assert_eq!(state.dropped, 0, "a clipped line is still a line");
        let kept = &ring.tail(1)[0];
        assert_eq!(kept.text.len(), LINE_BYTES);
        assert!(kept.text.ends_with('…'), "{}", &kept.text[LINE_BYTES - 8..]);
    }

    #[test]
    fn a_clip_never_cuts_a_character() {
        let mut ring = Ring::new();
        // 400 × 中 is 1200 bytes, and 512 is not a multiple of 3, so a byte cut lands mid-rune.
        ring.push(&"中".repeat(400), at(1));
        let held = ring.tail(1);
        let kept = &held[0].text;
        assert!(kept.ends_with('…'), "{kept}");
        assert!(kept.len() <= LINE_BYTES, "{}", kept.len());
        // Everything before the ellipsis is whole runes of the original, and there is no
        // replacement character, which is what a mid-rune cut would leave behind.
        let body = kept.trim_end_matches('…');
        assert!(body.chars().all(|c| c == '中'), "{body}");
        assert!(!kept.contains('\u{fffd}'), "{kept}");
        assert!(body.is_char_boundary(body.len()));
    }

    #[test]
    fn the_newest_line_is_last_as_it_reads_in_the_journal() {
        let mut ring = Ring::new();
        for (n, text) in ["first", "second", "third"].iter().enumerate() {
            ring.push(text, at(n as u64));
        }
        let held = ring.tail(99);
        let texts: Vec<&str> = held.iter().map(|l| l.as_str()).collect();
        assert_eq!(texts, ["first", "second", "third"]);
        assert_eq!(ring.tail(1).len(), 1);
        assert_eq!(ring.tail(1)[0].text, "third");
    }

    #[test]
    fn an_identical_line_becomes_a_count_at_the_newest_time() {
        let mut ring = Ring::new();
        ring.push("192.0.2.7: not on a local network", at(1));
        for n in 2..=5 {
            ring.push("192.0.2.7: not on a local network", at(n));
        }
        let held = ring.tail(9);
        assert_eq!(held.len(), 1, "a flood is one row, not four");
        assert_eq!(held[0].repeats, 4);
        assert_eq!(held[0].at, at(5));
        assert_eq!(ring.state().dropped, 0, "collapsing is not forgetting");
    }

    #[test]
    fn a_different_line_ends_the_count() {
        let mut ring = Ring::new();
        ring.push("a", at(1));
        ring.push("a", at(2));
        ring.push("b", at(3));
        ring.push("a", at(4));
        let held = ring.tail(9);
        assert_eq!(held.len(), 3);
        assert_eq!(held[0].repeats, 1);
        assert_eq!(held[1].repeats, 0);
        assert_eq!(held[2].repeats, 0);
    }

    #[test]
    fn a_control_character_does_not_reach_the_page() {
        let mut ring = Ring::new();
        // The bytes a backend reaches for when it wants colour: an escape, and a bell.
        let mut line = String::from("\u{1b}[31mred\u{1b}[0m bell\u{7} tab\there");
        line.push_str(&of(10));
        ring.push(&line, at(1));
        let held = ring.tail(1);
        let kept = &held[0].text;
        assert!(
            !kept
                .chars()
                .any(|c| c.is_control() && c != '\t' && c != '\n'),
            "{kept:?}"
        );
        assert!(kept.contains("red"), "the words survive: {kept}");
        assert!(kept.contains('\t'), "a tab is layout, not garbage: {kept}");
    }

    #[test]
    fn a_tail_ask_larger_than_the_ring_returns_the_whole_ring() {
        let mut ring = Ring::new();
        ring.push("only", at(1));
        assert_eq!(ring.tail(usize::MAX).len(), 1);
        assert_eq!(ring.tail(0).len(), 0);
    }

    /// These two touch the process-wide ring, which cargo runs tests over in threads, so they
    /// ask only what another thread's line cannot break: that a line written here is present,
    /// and that it is present in order relative to itself.
    #[test]
    fn the_macro_writes_to_stderr_and_keeps_the_same_text() {
        let marker = format!("airsane-log-{}", std::process::id());
        logln!("{marker}: {0} + {1}", 1, 2);
        let held = tail(LINES);
        let line = held
            .iter()
            .find(|l| l.text.contains(&marker))
            .expect("the line the macro wrote is in the ring");
        assert_eq!(line.text, format!("{PREFIX}{marker}: 1 + 2"));
    }

    #[test]
    fn the_process_start_is_behind_us_and_the_state_answers() {
        assert!(uptime() < Duration::from_secs(60));
        assert!(started_at() <= SystemTime::now());
        // Not "the other test put a line in": the harness runs these on threads in no order, and
        // a state assertion that depends on a neighbour is a flake waiting for a scheduling luck.
        record(&format!("{PREFIX}the state answers when asked"));
        assert!(state().held > 0, "and the ring counts what it holds");
    }

    /// The anchor belongs to the process, not to whoever asks. Measured on the box before
    /// `mark_start` was wired into `main`: a daemon started at 18:15:51 printed "started at
    /// 18:16:15", because 18:16:15 was the first time anybody read the page.
    #[test]
    fn marking_the_start_twice_leaves_the_moment_where_it_was() {
        mark_start();
        let first = started_at();
        let young = uptime();
        std::thread::sleep(Duration::from_millis(20));
        mark_start();
        assert_eq!(first, started_at(), "a second mark does not move the process's start");
        assert!(uptime() > young, "and the age keeps running from the first one");
        record(&format!("{PREFIX}the line after the anchor"));
        let line = tail(LINES)
            .into_iter()
            .rev()
            .find(|l| l.text.ends_with("the line after the anchor"))
            .expect("the line just recorded is the one asked for");
        assert!(
            started_at() <= line.at,
            "every line the page prints is later than the start it prints beside them"
        );
    }

    /// The three shapes a payload arrives in, and the `&*` that makes the downcasts land. Every
    /// one of these boxes went through the same `Box<dyn Any + Send>` a `catch_unwind` hands back:
    /// ask the box instead of its contents and all three read as "no message", which is the bug
    /// this function was written for.
    #[test]
    fn a_payload_says_what_it_said_whatever_it_was() {
        let literal: Box<dyn std::any::Any + Send> =
            Box::new("index out of bounds: the len is 850 but the index is 850");
        assert_eq!(
            panic_text(&*literal),
            "index out of bounds: the len is 850 but the index is 850"
        );
        let formatted: Box<dyn std::any::Any + Send> =
            Box::new(format!("called `Option::unwrap()` on a `None` value at {}", 7));
        assert_eq!(
            panic_text(&*formatted),
            "called `Option::unwrap()` on a `None` value at 7"
        );
        let mute: Box<dyn std::any::Any + Send> = Box::new(7u8);
        assert_eq!(panic_text(&*mute), "a panic that carried no message");
    }
}
