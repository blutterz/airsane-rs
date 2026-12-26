# Changelog

Every entry is what was **measured**, not what was intended. `DEPLOY.md` carries the full
acceptance record; this file is the short version, newest first.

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
