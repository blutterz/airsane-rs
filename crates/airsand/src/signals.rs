//! `SIGTERM` and `SIGHUP`, without a signal-hook crate.
//!
//! Upstream answers both by tearing the daemon down and rebuilding it in the same
//! process — `SIGHUP` ends the accept loop, whose enclosing loop then withdraws every
//! announcement, closes and rebinds every listener, and runs `sane_init` plus a full
//! re-enumeration through some seventy backends again. That is the window it dies in
//! (DEPLOY.md, *What the old daemon dies of*), and the second of its deaths is a process
//! that answered no exit path at all until systemd took it by force.
//!
//! Here a signal only sets a flag, and the flag is read by a loop that is awake every
//! 500 ms and holds nothing: no device, no backend, no listener of its own to close. The
//! two are therefore not the same request — `Stop::Reload` keeps the socket, `Stop::Exit`
//! returns from the process — and neither is answered by code that can block.
//!
//! The four calls are declared here rather than taken from a crate, as `uevent.rs` does
//! for its own: this workspace links nothing beyond what the standard library already
//! pulls in, so a cross build still needs no more than a linker.

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use std::sync::Arc;

/// Windows has no `sigwaitinfo` and no supervisor that sends these two as requests. The
/// daemon serves until the accept loop fails, which is all it did before this file.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn watch(_server: Arc<airsane_escl::Server>) {}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn block() {}

/// Nothing was taken, so there is nothing to hand back.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn unblock() {}

#[cfg(target_os = "linux")]
mod imp {
    use airsane_log::logln;
    use std::sync::Arc;

    /// `SIGHUP` and `SIGTERM` are these numbers on every unix this runs on, and are the
    /// only two this daemon turns into requests.
    const SIGHUP: i32 = 1;
    const SIGTERM: i32 = 15;
    /// `SIG_BLOCK`, from `bits/signal.h`.
    const SIG_BLOCK: i32 = 0;
    /// `SIG_UNBLOCK`.
    const SIG_UNBLOCK: i32 = 1;

    /// glibc's `sigset_t` is `_SIGSET_NWORDS` `unsigned long`s sized for 1024 signals —
    /// 128 bytes whether a `long` is four or eight wide. Generous and correct: the calls
    /// below read that many bytes and no more.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SigSet {
        words: [u64; 16],
    }

    extern "C" {
        fn sigemptyset(set: *mut SigSet) -> i32;
        fn sigaddset(set: *mut SigSet, signum: i32) -> i32;
        fn sigprocmask(how: i32, new: *const SigSet, old: *mut SigSet) -> i32;
        fn sigwaitinfo(set: *const SigSet, info: *mut u8) -> i32;
    }

    /// The two, as a `sigset_t`.
    fn the_two() -> SigSet {
        let mut set = SigSet { words: [0; 16] };
        unsafe {
            sigemptyset(&mut set);
            sigaddset(&mut set, SIGHUP);
            sigaddset(&mut set, SIGTERM);
        }
        set
    }

    /// Take the two away from the default disposition, in this thread and in every thread
    /// spawned after it.
    ///
    /// This has to be the daemon's first act, before the publisher's thread and before the
    /// worker that reads an option model: a thread that does not block them is a candidate
    /// for the default action, and the kernel may then answer a `SIGTERM` by killing
    /// through that thread instead of asking the waiter below. Measured with this call in
    /// the later position it used to occupy, two of the daemon's four threads ran with
    /// `SigBlk: 0` and a `kill -HUP` produced nothing at all.
    ///
    /// The cost of blocking is that a `SIGTERM` nobody acts on becomes a `SIGKILL` from
    /// the service manager after `TimeoutStopSec` — which is why nothing that reads these
    /// flags is allowed to block, and why the unit is `KillMode=process`: the children
    /// have no handler for either of these two either, and are meant to leave on the EOF
    /// their parent's exit puts in front of them rather than on a signal.
    ///
    /// Checked through `/proc/<pid>/task/*/status`, which reports the waiter's own
    /// `SigBlk` as zero for exactly these two: a thread parked in `rt_sigtimedwait` has
    /// the set it waits on cleared from its mask until it returns. Every other thread has
    /// to show the mask, and the waiter is the one to tell apart by `wchan`.
    pub fn block() {
        let set = the_two();
        if unsafe { sigprocmask(SIG_BLOCK, &set, std::ptr::null_mut()) } < 0 {
            logln!(
                "warning: cannot block SIGHUP/SIGTERM; a signal will kill rather \
                 than reload"
            );
        }
    }

    /// Hand them back, which is what a child needs: it inherits the mask above across
    /// `fork` and `exec`, and whoever is debugging one reaches for a bare `kill` long
    /// before they reach for the socket.
    pub fn unblock() {
        let set = the_two();
        // Failing here means the mask was never in the way, which is the state wanted.
        let _ = unsafe { sigprocmask(SIG_UNBLOCK, &set, std::ptr::null_mut()) };
    }

    /// Wait for the two in a thread that outlives every request the daemon answers, and
    /// turn each into a flag rather than an action. [`block`] has to have run first, in a
    /// process that had not yet spawned anything.
    pub fn watch(server: Arc<airsane_escl::Server>) {
        let mask = the_two();
        std::thread::spawn(move || loop {
            // The second argument is `siginfo_t*`, and nothing here needs the si_code.
            // A negative answer is `EINTR` — from the very signals being waited for, so
            // it is not news, and the loop asks again.
            let signal = unsafe { sigwaitinfo(&mask, std::ptr::null_mut()) };
            match signal {
                SIGHUP => {
                    logln!("SIGHUP: re-reading the files on the same socket");
                    server.request_reload();
                }
                SIGTERM => {
                    logln!("SIGTERM: withdrawing and exiting");
                    server.request_stop();
                }
                _ => {}
            }
        });
    }
}

#[cfg(target_os = "linux")]
pub use imp::{block, unblock, watch};

#[cfg(target_os = "macos")]
mod imp {
    use airsane_log::logln;
    use std::sync::Arc;

    const SIGHUP: i32 = 1;
    const SIGTERM: i32 = 15;
    const SIG_BLOCK: i32 = 1;
    const SIG_UNBLOCK: i32 = 2;

    // Darwin's __darwin_sigset_t is a 32-bit value.
    #[repr(transparent)]
    #[derive(Clone, Copy)]
    struct SigSet(u32);

    extern "C" {
        fn sigemptyset(set: *mut SigSet) -> i32;
        fn sigaddset(set: *mut SigSet, signum: i32) -> i32;
        #[cfg(test)]
        fn sigismember(set: *const SigSet, signum: i32) -> i32;
        fn sigprocmask(how: i32, new: *const SigSet, old: *mut SigSet) -> i32;
        fn sigwait(set: *const SigSet, signal: *mut i32) -> i32;
    }

    fn the_two() -> SigSet {
        let mut set = SigSet(0);
        unsafe {
            sigemptyset(&mut set);
            sigaddset(&mut set, SIGHUP);
            sigaddset(&mut set, SIGTERM);
        }
        set
    }

    pub fn block() {
        let set = the_two();
        if unsafe { sigprocmask(SIG_BLOCK, &set, std::ptr::null_mut()) } < 0 {
            logln!(
                "warning: cannot block SIGHUP/SIGTERM; a signal will kill rather \
                 than reload"
            );
        }
    }

    pub fn unblock() {
        let set = the_two();
        let _ = unsafe { sigprocmask(SIG_UNBLOCK, &set, std::ptr::null_mut()) };
    }

    pub fn watch(server: Arc<airsane_escl::Server>) {
        let mask = the_two();
        std::thread::spawn(move || loop {
            let mut signal = 0;
            if unsafe { sigwait(&mask, &mut signal) } != 0 {
                continue;
            }
            match signal {
                SIGHUP => {
                    logln!("SIGHUP: re-reading the files on the same socket");
                    server.request_reload();
                }
                SIGTERM => {
                    logln!("SIGTERM: withdrawing and exiting");
                    server.request_stop();
                }
                _ => {}
            }
        });
    }

    #[cfg(test)]
    mod tests {
        use super::{sigismember, the_two, SigSet, SIGHUP, SIGTERM};
        use std::mem::size_of;

        #[test]
        fn darwin_signal_set_matches_its_abi_and_contains_both_signals() {
            let set = the_two();
            assert_eq!(size_of::<SigSet>(), size_of::<u32>());
            unsafe {
                assert_eq!(sigismember(&set, SIGHUP), 1);
                assert_eq!(sigismember(&set, SIGTERM), 1);
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::{block, unblock, watch};
