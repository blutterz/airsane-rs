//! The handful of libc calls a netlink socket needs, in one place.
//!
//! This was `uevent.rs`'s private `mod socket` until a second listener arrived — the
//! kernel's account of *addresses*, on [`NETLINK_ROUTE`], which is a different protocol over
//! the same three calls. Copying the `#[repr(C)]` declarations instead of sharing them would
//! have been the smaller cost, except that two copies then disagree silently the first time
//! one of them is wrong, and a wrong netlink structure is not an error: the bind succeeds,
//! the socket simply never says anything.
//!
//! The calls are declared here rather than taken from a crate, as `signals.rs` does for its
//! own: this workspace links nothing beyond what the standard library already pulls in, so a
//! cross build still needs no more than a linker. The constants and the one structure the
//! kernel reads are live everywhere, because the assertions about their values and their
//! layout are worth running on the machine that is not the box; the calls themselves are
//! `#[cfg(unix)]`.

pub const AF_NETLINK: i32 = 16;
/// What `udev` listens to, and what the device watcher binds.
pub const NETLINK_KOBJECT_UEVENT: i32 = 15;
/// Routing and interface state, which is where a box's own addresses are announced.
pub const NETLINK_ROUTE: i32 = 0;
/// `RTMGRP_IPV4_IFADDR`, from `linux/rtnetlink.h`.
pub const RTMGRP_IPV4_IFADDR: u32 = 0x10;
/// `RTMGRP_IPV6_IFADDR`, from `linux/rtnetlink.h`.
///
/// Not the tidy `0x2` a bit index would suggest, and not `0x1` either — the low four bits are
/// `LINK`, `NOTIFY`, `NEIGH` and `TC`, which is what a mask of `0x1` or `0x11` binds instead:
/// a socket that is noisy about interface flaps and silent about the prefix the box just
/// lost. Neither mistake is an error of any kind, which is why the number is written down with
/// its test. Both were read off the box's own header rather than remembered.
pub const RTMGRP_IPV6_IFADDR: u32 = 0x100;
/// Both address groups, which is the whole of what the address watcher asks the kernel for.
pub const IFADDR_GROUPS: u32 = RTMGRP_IPV4_IFADDR | RTMGRP_IPV6_IFADDR;
/// Group 1 of `NETLINK_KOBJECT_UEVENT` is the kernel's own events. Group 2 is `udevd`'s
/// rewritten copies of them, and a box where it is not running has nothing to say with it.
pub const KERNEL_UEVENT_GROUP: u32 = 1;

/// What `bind` is handed. The kernel reads `groups` as a bitmask, so a structure that is one
/// field narrower or wider than twelve bytes is a socket that binds and hears nothing.
#[repr(C)]
pub struct SockaddrNl {
    pub family: u16,
    pub pad: u16,
    /// `0` asks the kernel to name this socket, which is what a listener that never sends
    /// anything wants.
    pub pid: u32,
    pub groups: u32,
}

#[cfg(unix)]
mod imp {
    use super::SockaddrNl;
    use std::io;

    /// `SOCK_RAW`.
    const SOCK_RAW: i32 = 3;
    /// `SOCK_CLOEXEC`, so a backend child never inherits the kernel's feed across exec.
    const SOCK_CLOEXEC: i32 = 0o2000000;
    /// `MSG_DONTWAIT`, so reading is a question rather than a place the daemon can stop.
    const MSG_DONTWAIT: i32 = 0x40;
    /// `POLLIN`, from `poll.h`.
    const POLLIN: i16 = 0x0001;

    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }

    impl PollFd {
        fn waiting(fd: i32) -> PollFd {
            PollFd {
                fd,
                events: POLLIN,
                revents: 0,
            }
        }
    }

    extern "C" {
        fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
        fn bind(fd: i32, addr: *const SockaddrNl, len: u32) -> i32;
        fn recv(fd: i32, buf: *mut u8, len: usize, flags: i32) -> isize;
        fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> i32;
        fn close(fd: i32) -> i32;
    }

    /// Open a netlink socket on `protocol` and join `groups`, which are the protocol's own
    /// multicast groups. Listening on a netlink group asks for no privilege — `ip monitor
    /// addr` does it as anybody — so a refusal is a box that has decided netlink is not for
    /// this user, and the caller's answer is to poll the same facts out of a file.
    pub fn open(protocol: i32, groups: u32) -> io::Result<i32> {
        let fd = unsafe {
            socket(
                super::AF_NETLINK,
                SOCK_RAW | SOCK_CLOEXEC,
                protocol,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let addr = SockaddrNl {
            family: super::AF_NETLINK as u16,
            pad: 0,
            pid: 0,
            groups,
        };
        let len = std::mem::size_of::<SockaddrNl>() as u32;
        if unsafe { bind(fd, &addr, len) } < 0 {
            let error = io::Error::last_os_error();
            unsafe { close(fd) };
            return Err(error);
        }
        Ok(fd)
    }

    /// Whether a `recv` here would return at once. `poll`'s own answer: `1` when the socket
    /// has a datagram, `0` when it has none — the normal reply from a box whose scanner is
    /// happily plugged in and whose addresses are not moving — and negative when the socket
    /// itself is broken. Only the last of those says anything about the socket's future.
    pub fn ready(fd: i32) -> i32 {
        let mut waiting = PollFd::waiting(fd);
        unsafe { poll(&mut waiting, 1, 0) }
    }

    /// One datagram, or `None` when the queue is empty. `EAGAIN`, an interrupted call and a
    /// broken socket are all `-1` here, and telling them apart needs thread-local errno for
    /// no benefit: whether the socket is worth asking again is [`ready`]'s answer, and this is
    /// only reached after it has said yes.
    pub fn take(fd: i32, buf: &mut [u8]) -> Option<usize> {
        let read = unsafe { recv(fd, buf.as_mut_ptr(), buf.len(), MSG_DONTWAIT) };
        (read > 0).then_some(read as usize)
    }

    pub fn shut(fd: i32) {
        unsafe { close(fd) };
    }
}

#[cfg(unix)]
pub use imp::{open, ready, shut, take};

#[cfg(test)]
mod tests {
    use super::*;

    /// The mask the address listener binds, as the kernel's own headers number it. `0x11` is
    /// the mask a remembered `0x1` makes, and a socket bound to it is not silent — it is
    /// *loud*, on interface flaps, while the prefix the box just lost goes unannounced.
    #[test]
    fn the_two_address_groups_are_the_ones_the_headers_number() {
        assert_eq!(RTMGRP_IPV4_IFADDR, 0x10);
        assert_eq!(RTMGRP_IPV6_IFADDR, 0x100, "not 0x1, which is RTMGRP_LINK");
        assert_eq!(IFADDR_GROUPS, 0x110);
        assert_eq!(KERNEL_UEVENT_GROUP, 1, "group 1, not bit 1 of a different mask");
    }

    /// `AF_NETLINK` is 16 on every linux this runs on, and the two protocols the daemon uses
    /// are 15 and 0 — the latter worth writing down because 0 reads like a mistake.
    #[test]
    fn the_protocol_numbers_are_the_ones_this_kernel_uses() {
        assert_eq!(AF_NETLINK, 16);
        assert_eq!(NETLINK_ROUTE, 0);
        assert_eq!(NETLINK_KOBJECT_UEVENT, 15);
    }

    #[test]
    fn the_bind_address_is_the_shape_the_kernel_reads() {
        assert_eq!(std::mem::size_of::<SockaddrNl>(), 12);
        let addr = SockaddrNl {
            family: AF_NETLINK as u16,
            pad: 0,
            pid: 0,
            groups: IFADDR_GROUPS,
        };
        let bytes =
            unsafe { std::slice::from_raw_parts(&addr as *const SockaddrNl as *const u8, 12) };
        assert_eq!(&bytes[0..2], &(AF_NETLINK as u16).to_ne_bytes());
        assert_eq!(&bytes[2..8], &[0; 6], "the pad and the pid are both zero");
        assert_eq!(&bytes[8..12], &IFADDR_GROUPS.to_ne_bytes());
    }
}
