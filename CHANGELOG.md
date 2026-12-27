# Changelog

Every entry is what was **measured**, not what was intended. `DEPLOY.md` carries the full
acceptance record; this file is the short version, newest first.

## 0.1.1 — 2026-12-27

Second packaged release. `airsand_0.1.1_armhf.deb` (1,718,158 B,
sha256 `72882e337504fa7cf0c008d5bea1da547133649593dec0bd6b2fce93628cdc78`), 17 commits on top of
`v0.1.0`, armhf only for the same reason: that is the target this box has executed.

Most of 0.1.0's **known not to work** list is not true any more:

- **TIFF is a format, not a refusal** — encoded a row at a time so a page is never held in RAM
  (`#55`), and the lossless half of the dropdown is real: a filed PNG's IDAT payloads are already
  the zlib stream `/FlateDecode /Predictor 15` undoes, so `PDF (TIF | 无压缩)` wraps those same
  bytes with no C dependency (`#72`). `PDF (TIF | LZW)` and `PDF (PNG | …)` are refused rather than
  offered, because they would be those bytes under another label.
- **Multi-page documents**: filed pages merge into one PDF or TIFF at their own sizes (`#57`), and
  a batch of a one-page format lands as **one ZIP row** the way the other implementation does it
  (`#78`) instead of one row per sheet.
- **Batch scanning works on a flatbed**, which it could not here until the protocol was read from
  the dialog rather than the spec: a batch is not one running session, because `epsonscan2` answers
  the first `sane_start` of a `sane_open` on the glass and nothing after — so every press opens the
  device again (`#73`), and 取消 deletes the `.batch-*` directory it is standing over instead of
  leaving 1.1 MB of orphan behind (`#76`, `#77`).
- **Brightness, contrast, threshold and rotate are written to the device** (`#54`, `#79`, `#80`), so
  the tone and the angle cost no resampling: `rotate "90 degrees"` measured `472×236` → `236×472`,
  and an angle the backend has not published is named in the log, not approximated.
- **The standard's own spellings are read** — `ColorSpace`, `BitsPerChannel`, `ScanArea` with
  `pwg:TopLeftX` (`#70`) — and the offset a page asks for is the offset the picture has (`#71`).
- **A scanner somebody else is holding no longer takes the service down** (`#75`). It used to be
  `no scanners to advertise` and `exit 1`, and `StartLimitBurst` did the rest: `:8090` dark for the
  length of a wedged `scanimage`. Now the port opens, the device is a name on a waiting list, and the
  watcher asks again on a 5 s → 60 s clock. Measured with the interface held for 91 s: `active`,
  `/api/v1/context` 200 eleven seconds after the restart with `devices: []`, `ScannerCapabilities`
  404, zero `_uscan` records published, and — after the holder finished and nobody touched the
  daemon — `the option model is in, and the scanner is served` with the device and its 3 records back.

Still not working, still said rather than hidden: no filters (`#58`), no OCR (`#59`), a deep link
like `/settings` is `404` until the SPA fallback lands, `access.conf`'s local networks are frozen at
startup so a new IPv6 prefix is locked out until a reload (`#46`), and there is no `--version` —
`--help` prints the knobs and the artifact's identity is its sha256.

Verification for this build: 15 ARM suites **466 green / 0 failed** (`airsane_escl` 233,
`airsane_config` 49, `airsand` 5, `airsane_encode` 81, `scan_path` 25, and the rest in
`DEPLOY.md`). Installed and serving on the box as `/usr/local/bin/airsand` (`9ed39a5e5f07a9b5…`,
3,170,004 B — the same bytes `usr/bin/airsand` in this package), MainPID 30399, `NRestarts` 0,
`grep -c libsane /proc/30399/maps` = 0, 1 scanner, 3 `_uscan._tcp` records, UI bundle
`assets/index-DKkYz7cG.js`.

## 0.1.0 — 2026-12-27

First packaged release. `airsand_0.1.0_armhf.deb` (1,658,130 B,
sha256 `eb01bbdadca922c008b7373f519a77827372cec1a5c29c73c30ecfa3737d6a4f`).

**armhf only, on purpose**: that is the one target this daemon has been run and measured on
(an EPSON L3210 behind an armv7 Ubuntu 20.04 box). An amd64 build would be bytes nobody has
executed; `./scripts/package.sh` takes `AIRSANE_TARGET` and `DEB_ARCH` when there is a machine
to test on.

What it does:

- Serves a USB SANE scanner over **eSCL**, so Windows / iOS / Android add it as a network
  scanner. Verified by adding it from Windows and scanning.
- Answers IPv4 and IPv6, and publishes `_uscan._tcp` / `_uscans._tcp` through avahi (`dlopen`ed).
- The backend runs in a **child process per scan**; the daemon that answers the LAN maps no
  `libsane` (`grep -c libsane /proc/<pid>/maps` = 0). An unplug mid-page costs that page and one
  child, not the service — the failure this exists for, tested offline (`lost_device`: 7 tests)
  and on the box.
- Serves a web page at `:8090/`: scan, preview polled at 1 Hz, kept files with a thumbnail per
  row, rename/download/delete, zh-CN and en.
- Keeps scans in `/var/lib/airsand/scans` with a 512 MiB / 30 day retention swept before each write.

Known not to work, all of it said rather than hidden:

- No TIFF output, no filters, no OCR, no brightness/contrast, no multi-page PDF or TIFF.
  A `pipeline` the daemon cannot make is answered `400` naming the pipeline, never silently
  substituted.
- `POST /api/v1/files/{name}/actions/{action}` is `501`, and a deep link like `/settings`
  404s until the SPA fallback lands.
- A `batch: "manual"` scan keeps its first page and logs the rest.
- A second job opened while the backend is still coming down from the first loses its child
  intermittently (2 of 8 back-to-back real A4 pages). Both sides now say what happened; the
  cause is not named yet.
- `/etc/airsane/access.conf`'s local networks are read at startup, so an IPv6 prefix change
  locks out clients with the new address until a reload.

Install:

```sh
sudo dpkg -i airsand_0.1.0_armhf.deb     # enables and starts airsand.service
systemctl status airsand
journalctl -u airsand -n
```

If the C++ `airsaned` is serving the same scanner, stop it first: both default to `:8090` and
both announce `_uscan._tcp`, and two records is two entries per phone. `packaging/README.Debian`
(inside the package at `/usr/share/doc/airsand/`) covers paths, unit overrides and what the
package deliberately does not own.
