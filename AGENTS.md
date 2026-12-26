# AirSane in Rust — the rules a session has to keep

Based on the idea of SimulPiscator/AirSane. Since 2026-12-26 this daemon **is** the service:
`airsand.service` on `:8090`, `User=saned`, installed from `scripts/airsand.service`. The C++
`airsaned` is `stop`ped and `disable`d with its binary left on disk for a rollback.
`DEPLOY.md` is the operational record — measured numbers, acceptance items, and the reasons
behind each rule below. This file is only the rules.

## The bar

- An unplug must not crash the daemon and must not strand the printer. That is the whole
  reason this daemon exists; anything that makes a dead device wedge the process is a bug.
- eSCL that Windows can add and scan from, and IPv6 kept. The L3210 has no WiFi and no ADF —
  this box is the only reason it is reachable.
- The scan page follows scanservjs's shape. The end state removes scanservjs too.
- License is `MIT` (changed from `GPL-3.0-or-later` on 2026-12-27 by the owner). The
  licence question is closed — do not raise it, and do not re-open it in a doc.

## Never without asking first

2026-12-26 起，用户给的是**长期批准**："以后不用我批准"。所以下面这些不用再问，做完报数就行：

- `systemctl restart`/`reload`/`kill -HUP` of `airsand`，以及把 `staging/airsand-<HHMMSS>`
  装上 `/usr/local/bin/airsand`（`cp` 到 `.new` + `chmod 755` + `mv -f`；直接 `cp` 覆盖运行中的
  二进制会 `ETXTBSY`）。装新产物 + 重启就是这个项目的日常。
- 编辑 `/etc/systemd/system/airsand.service`、`/etc/airsane/*.conf`。改前先读回现值，改完贴 diff。
- 动纸的扫描和打印测试页。**不必先请求，但必须在回复里说这一趟要过玻璃**，并且别一次扫一堆——
  每趟都要拿到能比的东西（尺寸、字节、日志行）才算这一趟值得。

仍然单独批准，一句长期批准不覆盖它们（这些会弄掉回滚的路或弄僵盒子）：

- 删除 `/usr/local/bin/airsaned` 或 `apt remove airsaned`：回滚靠它们。
- 重启整机、`ip -6 addr add/del` on `wlan0`、给打印机做 USB reset、发布第二条 `_uscan`
  记录、在 `:8090` 上绑第二个监听。
- `enable --now airsaned`、`mask` 任何单元。
- `systemctl kill -TERM`/`kill -KILL`：停服务走 `restart`，别绕过 `ExecStop`。

`scripts/deploy.sh install` 仍然 exit 3，而且这是对的：没有任何东西通过那个脚本安装。
单元文件是手抄过去的，来源是 `scripts/airsand.service`。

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
- GitHub: `git push` over SSH works from here, the API does not. The box is the only machine on
  this network that reaches `api.github.com`, and only with the address pinned — its resolver
  answers `140.82.113.4`, which is github.com's edge and returns `301` for an API path. Pin the
  real ones with `curl --resolve`; the release of 0.1.0 was created that way, and
  `DEPLOY.md` ("0.1.0, packaged and published") has the addresses and the token-on-stdin
  arrangement.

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
