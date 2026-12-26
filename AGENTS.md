# AirSane in Rust — the rules a session has to keep

A rewrite of SimulPiscator/AirSane. Since 2026-12-26 this daemon **is** the service:
`airsand.service` on `:8090`, `User=saned`, installed from `scripts/airsand.service`. The C++
`airsaned` is `stop`ped and `disable`d with its binary left on disk for a rollback.
`DEPLOY.md` is the operational record — measured numbers, acceptance items, and the reasons
behind each rule below. This file is only the rules.

## The bar

- An unplug must not crash the daemon and must not strand the printer. That is the whole
  reason the rewrite exists; anything that makes a dead device wedge the process is a bug.
- eSCL that Windows can add and scan from, and IPv6 kept. The L3210 has no WiFi and no ADF —
  this box is the only reason it is reachable.
- The scan page follows scanservjs's shape. The end state removes scanservjs too.
- License stays `GPL-3.0-or-later`.

## Never without asking first

- `systemctl` on anything: not `restart`/`reload`/`kill -HUP`/`kill -TERM` of `airsand`, not
  `enable --now airsaned`, not `mask`. Each one is approved individually, and one approval does
  not cover the next.
- Editing anything under `/etc` — the unit at `/etc/systemd/system/airsand.service`,
  `/etc/airsane/*.conf`, `/etc/default/airsane` (that file belongs to the C++ daemon; this
  unit deliberately does not read it).
- Deleting `/usr/local/bin/airsaned` or `apt remove airsaned`: the rollback depends on them.
- A reboot of the box, `ip -6 addr add/del` on `wlan0`, a USB reset of the printer, publishing
  a second `_uscan` record, or binding a second listener to `:8090`.
- Anything that moves paper or prints a test page. Before a real scan, say so in the reply.
- `scripts/deploy.sh install` still exits 3 and that is correct: nothing installs via that
  script. The unit is copied by hand, from `scripts/airsand.service`.

## The box

- `root@192.168.1.100`, taken from `.deploy.env` as `DEPLOY_HOST`; always `ssh -o
  BatchMode=yes`. Never ask for, accept, or type an SSH password — key auth or stop.
- Ubuntu 20.04, armv7l, glibc 2.31, 4 cores, 931 MB RAM, 6.6 GB root. If cargo does run
  there, `-j2`: four parallel `rustc` reach the OOM killer and look like a broken build.
- Sources at `/opt/airsane-src`. What serves `:8090` is `/usr/local/bin/airsand`, started by
  `airsand.service`; read its log with `journalctl -u airsand`. The older hand-run arrangement
  (`staging/airsand-<HHMMSS>` under `setsid bash run.sh`, logging to `/tmp/airsand-8091.log`) is
  retired — nothing listens on `:8091` any more.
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
