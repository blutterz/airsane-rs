# airsane-rs

[![armv7 tests](https://github.com/blutterz/airsane-rs/actions/workflows/armv7-tests.yml/badge.svg?branch=main)](https://github.com/blutterz/airsane-rs/actions/workflows/armv7-tests.yml)
[![macOS tests](https://github.com/blutterz/airsane-rs/actions/workflows/macos-tests.yml/badge.svg?branch=main)](https://github.com/blutterz/airsane-rs/actions/workflows/macos-tests.yml)
[![Release](https://img.shields.io/github/v/release/blutterz/airsane-rs)](https://github.com/blutterz/airsane-rs/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

[简体中文](README.zh-CN.md)

Built on the idea of [AirSane](https://github.com/SimulPiscator/AirSane): a bridge
that takes a SANE scanner and serves it over **eSCL**, so an iPhone, an Android
phone or Windows can add a USB-only scanner as a network scanner.

The reason for the idea is one specific failure. When the scanner disappears —
a router reboot, an unplugged USB cable, a backend that loses its device — the
SANE backend can segfault, and in the C++ daemon the backend runs *in* the
daemon, so the daemon dies with it and every client loses the scanner until
something restarts the service. Here the daemon never touches a backend:

    airsand (protocol only)          child process per scan
    ┌──────────────────────┐  fork   ┌──────────────────────────┐
    │ HTTP + eSCL XML      │────────▶│ dlopen libsane, sane_open │
    │ job state, spooling  │  pipe   │ option model, sane_read   │
    └──────────────────────┘◀────────┴──────────────────────────┘
       chunked image data, one frame per read

A device that dies costs one job and one process, never the service. The child
also watches its control pipe for EOF, so a daemon that is `kill -9`'d takes no
orphan holding the scanner: the child sees the pipe close and leaves.

## Layout

| crate | role |
| --- | --- |
| `airsane-sys` | Runtime `dlopen` of SANE (`libsane.so` or macOS `libsane.dylib`), C types and status codes. No `build.rs`, no link step, so a machine without SANE still builds. |
| `airsane-sane` | Safe option/value handling, the single-thread worker, the wire format, and the child-process proxy. |
| `airsane-escl` | HTTP/1.1, the eSCL documents, and the translation from a client's request to backend options. |
| `airsane-encode` | Row-at-a-time JPEG/PNG/PDF encoding of the SANE raster. |
| `airsane-mdns` | `_uscan._tcp` / `_uscans._tcp` publication through Linux Avahi or macOS Bonjour. |
| `airsane-config` | Command line, `airsane.conf`, `OptionsFile`, `AccessFile`. |
| `airsane-log` | The last 64 kB of what the daemon said, kept beside stderr for the status page. No dependencies, no threads, no files. |
| `airsand` | The daemon. |

HTTP, XML, UUIDv5, the mDNS records, the wall-clock stamps and the log ring are written by hand
rather than pulled in as dependencies: the third-party set is `png`, `jpeg-encoder`, `regex`,
`libloading`, `serde_json`, `rust-i18n` and `accept-language`. Everything speaks IPv6 as well as
IPv4.

## Status

Done:

- [x] `dlopen`-based backend access, option descriptors/values, cancel across threads.
- [x] Capabilities, Status, icon and a debug page — byte-for-byte against the live C++ daemon where the device is the same.
- [x] The process boundary: one child per device, two pipes (control + pixels), a length-prefixed frame protocol, and a fuzz-friendly wire module.
- [x] `ScanSettings` → backend options: hundredths of a millimetre, page names, `300dpi`, pixel-measured backends, resolutions and mode names snapped to what the device offers.
- [x] One page end to end: `ScanJobs` → a job the device's child holds → `NextDocument` streaming JPEG, PNG, or a PDF that wraps the JPEG. Verified on the scanner at the size and resolution asked for.
- [x] The backend lives only in children: the version, the device list and every option model are answered across the process boundary, so the process answering the LAN maps no `libsane` at all.
- [x] The failure this project exists for, tested without hardware: a device that vanishes mid-page costs that page and nothing else — the job then answers 404 instead of inviting the client to poll, the scanner keeps answering its status, and the next scan works. A cancel reaches a backend stuck inside `sane_read`.
- [x] `--job-timeout`, upstream's 120 seconds: a ticket nobody came back for stops holding its scanner, swept by the request that would otherwise have been told the device was busy rather than by a thread of its own.
- [x] `_uscan._tcp` publication through `libavahi-client`, opened with `dlopen` and driven from one thread: avahi-daemon owns port 5353, so being found means asking it to hold the record, and a box without it still serves eSCL. Off by default while the C++ daemon owns the broadcast; `--mdns-dump` prints the announcement without sending it.
- [x] macOS runtime support: SANE is resolved from Homebrew or dyld paths and stays in child processes; IOKit watches USB changes (with isolated SANE-list polling as a fallback), `getifaddrs` keeps `local on` rules current, Bonjour publishes scanner records, and the standalone defaults use port 8090. A launchd plist and install notes are under `packaging/macos`.
- [x] `options.conf`, per device: the icon and the note it is advertised with, the gamma a gray or colour scan is passed through, and the SANE options written in the order upstream writes them — before the source, after it, and never over what the client asked for. A key the device has never heard of is said in the job's log rather than dropped.

Shipped since 0.1.0, each of it measured on the box: the five row-local filters in the encoder
(`#58`, `#84`), a text layer read in a child *after* the file is delivered (`#59` — and that child
is now asked for two cores, because left alone it took 2.6 of the four), TIFF and the lossless
half of the format dropdown (`#55`, `#72`), a multi-page merge and one ZIP row for a one-page
batch (`#57`, `#78`), batch scanning on a flatbed, which needed the protocol read from the dialog
rather than the spec (`#73`, `#76`, `#77`), the device's own brightness / contrast / threshold /
rotate (`#54`, `#79`, `#80`), the Vue front end in place of the built-in form (`#66`–`#68`, `#89`),
zh-CN and en on both pages with a no-JavaScript light/dark switch on the status page (`#50`, `#91`),
and a `.deb` that installs the front end in the same step as the daemon (`#90`), and an
`access.conf` that reads itself again when one of the box's own addresses moves, so a new IPv6
prefix is answered a second later rather than locked out (`#46`), and a spool that says which
address deleted or renamed a kept page — an address, not a name, because nothing here logs in
(`#88`), and a `/log` page on the same port that prints the last 64 kB of what this process said —
`journalctl` stays the truth, but it needs a shell on the box, and the person standing next to the
printer has a phone (`#104`–`#108`).

Two things since: that `access.conf` reload now happens on a *moved* address rather than on any
kernel notification, because `RTM_NEWADDR` also arrives to refresh a lifetime, and the box was
re-reading its files 5 times in ten quiet minutes for nothing (`#109`); and the status page has an
address of its own — `/status` — which is what `/log`'s way back points at, what the front end
taking `/` left without one, and the only thing that still answers when no scanner is connected to
mount (`#110`).

Since 0.2.1 the *packaged* thing is the *running* thing on the box this is measured on:
`/usr/bin/airsand` under `/lib/systemd/system/airsand.service`, with one drop-in carrying that
box's `--keep-days=0`. Before it, a hand-copied unit in `/etc/systemd/system` outranked the
package's, so `dpkg -i` changed nothing about what answered `:8090` — which is a way for release
notes to be true about bytes and false about a machine.

The front end is served as *files*: `--client-dir` is a directory and a path that is not a file in it
is a `404` rather than the app shell, because the app routes on the hash — the address bar reads
`/#/settings` — so no navigation the page can make ever asks the server for `/settings`.

Open, and said rather than hidden: a per-channel threshold leaves a cyan fringe on
neutral strokes (`#85`); the unplug test
still owes a day-long poll showing no fd or task growth (`#9`); and there is no `--version` —
`--help` prints the knobs, `/api/v1/system` prints the version, and an artifact's identity is its
sha256.

Release notes are in [CHANGELOG.md](CHANGELOG.md); how this is tested against the real daemon
on a real EPSON L3210, and every measured number, are in
[DEPLOY.md](DEPLOY.md).

## Build and run

Rust 1.100.1 or newer. SANE is loaded at runtime, so the build needs no sane
headers; Linux needs `libsane.so` and a backend, while macOS can use Homebrew's
`sane-backends`.

```sh
cargo build --release
cargo test --workspace --features airsane-sane/stub,airsand/stub   # no hardware needed

./target/release/airsand --list                # what SANE reports
./target/release/airsand --dump-options="epsonscan2:EPSON L3210 Series"
./target/release/airsand --test-scan="epsonscan2:EPSON L3210 Series" > corner.pnm
./target/release/airsand --listen-port=8091    # :8090 is what the running service holds
./target/release/airsand --mdns-dump           # the discovery record, printed not sent
./target/release/airsand --mdns-announce=true  # publish it (two _uscan records means two entries per phone)
```

For macOS installation and launchd setup, see [`packaging/macos/README.md`](packaging/macos/README.md).

Every option is `--name=value`: a space between them is two tokens, and upstream
reads it the same way. `--help` prints that daemon's own table, checked against
`airsaned --help` byte for byte, and then the handful of options above that are
this build's. Anything this build does not act on yet is named on stderr at
startup, but only if it was actually typed.

`scripts/deploy.sh` syncs to a Linux build machine and runs a command there;
it refuses to install anything over a running `airsaned.service`.

```sh
./scripts/cross.sh                 # the armv7 binary, built here with zig
./scripts/ui.sh                    # the front end, built here with vite
./scripts/package.sh               # -> dist/airsand_<version>_armhf.deb
```

`scripts/package.sh` assembles the tree here and runs `dpkg-deb --build` on the deploy host —
one tar and one command, no compiling there — and installs nothing anywhere. It refuses to
package a binary that carries the stub backend or that is older than the sources.

## Licence

MIT. The upstream sources this work was written against are AirSane's, and nothing
of theirs is linked in; `ui/` carries its own license and stays on disk — see
`ui/UPSTREAM.md`.
