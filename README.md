# airsane-rs — Turn a USB-only scanner into a network scanner (eSCL / AirScan), in Rust

[![armv7 tests](https://github.com/blutterz/airsane-rs/actions/workflows/armv7-tests.yml/badge.svg?branch=main)](https://github.com/blutterz/airsane-rs/actions/workflows/armv7-tests.yml)
[![macOS tests](https://github.com/blutterz/airsane-rs/actions/workflows/macos-tests.yml/badge.svg?branch=main)](https://github.com/blutterz/airsane-rs/actions/workflows/macos-tests.yml)
[![Release](https://img.shields.io/github/v/release/blutterz/airsane-rs)](https://github.com/blutterz/airsane-rs/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

[简体中文](README.zh-CN.md)

**airsane-rs** is a SANE-to-eSCL (AirScan) bridge, based on the idea of
[AirSane](https://github.com/SimulPiscator/AirSane). It shares a USB scanner
over your local network so clients that support eSCL can discover and use it.
The daemon runs on Linux and macOS, supports IPv4 and IPv6, and keeps scanner
backends isolated from the process serving the network.

## Why this project

SANE backends are native code and can fail when a device disappears or stops
responding. If a backend runs inside the network daemon, a backend crash can
take down the service for every client. airsane-rs puts SANE work in a
per-device child process instead:

```text
airsand (HTTP and eSCL)       child process (SANE backend)
┌──────────────────────┐      ┌──────────────────────────┐
│ requests, job state, │ pipes│ device options and scans │
│ spool and responses  │◀────▶│ dlopen libsane           │
└──────────────────────┘      └──────────────────────────┘
```

The daemon does not load `libsane`; enumeration, device options, and scan data
cross the process boundary. If a backend or scanner fails, the affected child
and job can fail without taking down the network service. The child also watches
its control pipe, so it exits if the daemon disappears.

## Features

- eSCL / AirScan over HTTP, with IPv4 and IPv6.
- Scanner discovery via Avahi on Linux or Bonjour on macOS.
- SANE backend isolation in child processes, with device-change monitoring.
- JPEG, PNG, PDF, and TIFF output, batch scanning, and a web interface.
- Per-device options and access rules.
- English and Simplified Chinese interface.

## Client support

| Platform | Where to scan |
| --- | --- |
| iPhone / iPad | Notes, Files, or a third-party scanning app using the system's eSCL support. |
| Android | A scanning app that supports eSCL / AirScan. |
| Windows | Windows Fax and Scan or the Windows Scan app. |
| macOS | Image Capture. |

Discovery depends on the operating-system version, app, and local network.
If the scanner does not appear automatically, try an app that can add an
eSCL/AirScan scanner by its network address.

## Download

Prebuilt packages are attached to the
[latest GitHub Release](https://github.com/blutterz/airsane-rs/releases/latest).
The 0.2.6 release includes:

- Linux ARMv7 / `armhf`: [`airsand_0.2.6_armhf.deb`](https://github.com/blutterz/airsane-rs/releases/download/v0.2.6/airsand_0.2.6_armhf.deb)
- macOS Intel and Apple Silicon: [`airsand_0.2.6_macos_universal.tar.gz`](https://github.com/blutterz/airsane-rs/releases/download/v0.2.6/airsand_0.2.6_macos_universal.tar.gz)
- macOS Apple Silicon only: [`airsand_0.2.6_macos_arm64.tar.gz`](https://github.com/blutterz/airsane-rs/releases/download/v0.2.6/airsand_0.2.6_macos_arm64.tar.gz)

For macOS installation and launchd setup, see
[`packaging/macos/README.md`](packaging/macos/README.md). Linux package
installation details are included in the Debian package's `README.Debian`.

## Build and run

Rust 1.100.1 or newer is required to build. SANE headers are not needed at
build time because the daemon loads SANE at runtime. A supported SANE library
and backend are required at runtime; on macOS, install them with
`brew install sane-backends`.

```sh
cargo build --release
cargo test --workspace --features airsane-sane/stub,airsand/stub -- --test-threads=1
```

The stub tests do not need a scanner. To inspect or scan a device, use its SANE
device name:

```sh
./target/release/airsand --list
./target/release/airsand --dump-options="epsonscan2:EPSON L3210 Series"
./target/release/airsand --test-scan="epsonscan2:EPSON L3210 Series" > corner.pnm
```

To run a standalone server, choose an available port. The packaged Linux
service uses port `8090`.

```sh
./target/release/airsand --listen-port=8091 --mdns-announce=true
```

All options use `--name=value` syntax. Run `airsand --help` for the complete
list. mDNS announcements are optional; `--mdns-dump` prints the record without
publishing it.

## Project structure

| Crate | Purpose |
| --- | --- |
| `airsane-sys` | Runtime SANE loading, C types, and status codes. |
| `airsane-sane` | Device options, SANE worker, and child-process protocol. |
| `airsane-escl` | HTTP server, eSCL documents, and scan-job handling. |
| `airsane-encode` | JPEG, PNG, PDF, and TIFF output encoding. |
| `airsane-mdns` | Avahi and Bonjour service publication. |
| `airsane-config` | Command-line and configuration-file parsing. |
| `airsane-log` | Bounded in-memory daemon log used by the status page. |
| `airsand` | The daemon executable. |

See [CHANGELOG.md](CHANGELOG.md) for release notes and [DEPLOY.md](DEPLOY.md)
for implementation details and measured deployment records.

## License

The daemon is MIT licensed; see [LICENSE](LICENSE). The web interface is a
separate work that remains on disk and carries its own license; see
[`ui/UPSTREAM.md`](ui/UPSTREAM.md).
