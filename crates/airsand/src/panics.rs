//! A witness for the panics that no response body was waiting on.

use airsane_log::logln;
use std::panic::{self, AssertUnwindSafe};

/// Install the hook, once, on the daemon's own path.
///
/// A panic inside a response body is already handled where it happens: `http.rs:body_result`
/// catches it, turns it into an error the connection reports, and the line that error produces
/// goes through the ring like any other. What has no witness is a panic on a thread nobody is
/// waiting on — a connection thread, the re-detection loop, the address poller, the sweeper, the
/// signal reader, an OCR queue, a child's goodbye thread, an avahi callback. Those take the thread
/// with them and leave only the default hook's output behind, which is stderr and therefore not in
/// the buffer a phone can read.
///
/// `take_hook` keeps that output, `file:line` and `RUST_BACKTRACE` included, and this adds a copy
/// in the ring — so a panicked message lands on stderr twice. That is accepted on purpose: the
/// journal's format is not this daemon's to change, and the ring is the reason the hook exists.
///
/// Only the daemon branch installs it. A `--sane-child` is a separate process whose stderr the
/// parent does not read, and its panic is carried by the exit status and the `wait` that reads it;
/// a ring copy there would be a copy of the parent's lines and nothing else.
pub fn watch() {
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        previous(info);
        // Everything in here runs while the process is unwinding, and a hook that panics is an
        // `abort()` instead of a report — so the whole of it is caught, including the line build,
        // because `format!` allocates and allocation is what fails under memory pressure. The
        // catch itself cannot reach the ring: `record` takes its lock without calling anything
        // that could unwind, which is the property this hook depends on.
        let _ = panic::catch_unwind(AssertUnwindSafe(|| {
            let thread = std::thread::current();
            let place = match info.location() {
                Some(where_from) => format!("{}:{}", where_from.file(), where_from.line()),
                None => "no location".to_string(),
            };
            logln!(
                "panicked: {} (thread {} at {place})",
                airsane_log::panic_text(info.payload()),
                thread.name().unwrap_or("unnamed"),
            );
        }));
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hook is process-wide and this crate's binary runs its tests on threads, so the
    /// assertions are about a line carrying this test's own marker rather than about the buffer.
    #[test]
    fn a_panic_outside_a_body_leaves_a_line_the_page_can_show() {
        watch();
        let marker = format!("hooked panic {}", std::process::id());
        let caught = panic::catch_unwind(AssertUnwindSafe(|| {
            panic!("{marker} went wrong");
        }));
        assert!(caught.is_err(), "the panic reached the hook on the way out");
        let line = airsane_log::tail(airsane_log::LINES)
            .into_iter()
            .find(|held| held.text.contains(&marker))
            .expect("the hook kept what it printed");
        assert!(line.text.starts_with("airsand: panicked:"), "{}", line.text);
        assert!(line.text.contains("panics.rs"), "{}", line.text);
        assert!(
            line.text.contains("a_panic_outside_a_body_leaves_a_line_the_page_can_show"),
            "which thread died is part of what the line is for: {}",
            line.text
        );
    }
}
