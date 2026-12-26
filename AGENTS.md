# AirSane in Rust — the rules a session has to keep

A rewrite of SimulPiscator/AirSane: the C++ `airsaned` on `:8090` stays in service while this
one is built beside it on `:8091`. `DEPLOY.md` is the operational record — measured numbers,
acceptance items, and the reasons behind each rule below. This file is only the rules.

## The bar

- An unplug must not crash the daemon and must not strand the printer. That is the whole
  reason the rewrite exists; anything that makes a dead device wedge the process is a bug.
- eSCL that Windows can add and scan from, and IPv6 kept. The L3210 has no WiFi and no ADF —
  this box is the only reason it is reachable.
- The scan page follows scanservjs's shape. The end state removes both scanservjs and the
  C++ daemon.
- License stays `GPL-3.0-or-later`.

## Never without asking first

- Stopping, restarting or reloading `airsaned.service`, or binding this build to `:8090`.
  `deploy.sh install` refuses on purpose (`exit 3`); do not work around it.
- Any restart, `kill -HUP` or `kill -TERM` of the `:8091` daemon. Each one is approved
  individually, and one approval does not cover the next.
- Anything under `/etc` on the box, a reboot, `ip -6 addr add/del` on `wlan0`, a USB reset of
  the printer, publishing a second `_uscan` record.
- Anything that moves paper or prints a test page. Before a real scan, say so in the reply.

## The box

- `root@192.168.1.100`, taken from `.deploy.env` as `DEPLOY_HOST`; always `ssh -o
  BatchMode=yes`. Never ask for, accept, or type an SSH password — key auth or stop.
- Ubuntu 20.04, armv7l, glibc 2.31, 4 cores, 931 MB RAM, 6.6 GB root. If cargo does run
  there, `-j2`: four parallel `rustc` reach the OOM killer and look like a broken build.
- Sources at `/opt/airsane-src`. What serves `:8091` is `/opt/airsane-src/staging/airsand-<HHMMSS>`,
  started by `/opt/airsane-src/staging/run.sh`, logging to `/tmp/airsand-8091.log`.
- Do not compile there. Build here: `./scripts/cross.sh`, `--tests` for the ARM test
  binaries, `push` to stage one on the box without restarting anything. The box build is
  only the control that separates a linker problem from a code problem, and `target/` is
  gone, so it is a cold full build. `~/.rustup` and the vendor packages under `/root` stay
  for that one case.

## Secrets

- `.deploy.env` is untracked and holds a live `GH_TOKEN`. Never commit it, never echo its
  contents into a log, a commit message, or a document. Reference the value by name only.

## Code

- edition 2021, `rust-version = "1.100.1"`, `lto = "thin"`. No `libc` crate, no `build.rs`,
  no C dependency: libsane and avahi are `dlopen`ed at run time. Keep it that way — it is
  what makes the cross build a matter of picking a linker.
- The process answering the LAN must never map libsane. Enumeration and every option model
  go through a child, so `grep -c libsane /proc/<pid>/maps` stays `0`.
- Don't run `cargo fmt` across a crate; edit what the change needs and leave the rest.
- Commit messages: one imperative line saying why, then the measurement or the failure that
  justifies it. `git log` is the style guide.
