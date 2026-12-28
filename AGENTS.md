# AirSane in Rust — the rules a session has to keep

Based on the idea of SimulPiscator/AirSane. Since 2026-12-26 this daemon **is** the service:
`airsand.service` on `:8090`, `User=saned`. Since 0.2.1 that unit is the **packaged** one
(`/lib/systemd/system/airsand.service`, from `packaging/airsand.service`) plus one drop-in
(`/etc/systemd/system/airsand.service.d/box.conf`) carrying this box's `--keep-days=0`; the
hand-copied `/etc/systemd/system/airsand.service` that used to outrank both is kept at
`/root/airsand.service.hand-copy-165153`. `scripts/airsand.service` is now the route for a box
with no package. The C++ `airsaned` is stopped and disabled; its binary is **not** in
`/usr/local/bin` any more — the rollback copy is `/root/AirSane-master/build/airsaned` with
`airsaned.service` beside it, and it was never a dpkg package.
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

- `systemctl restart`/`reload`/`kill -HUP` of `airsand`，以及装新产物：现在是 `dpkg -i
  /root/airsand_<ver>_armhf.deb`（package.sh 的产物，unit + `/usr/bin/airsand` + `/usr/share/airsand/ui`
  一起换）；旧的 `staging/airsand-<HHMMSS>` 手装到 `/usr/local/bin/airsand` 仍然可用（`cp` 到 `.new` +
  `chmod 755` + `mv -f`；直接 `cp` 覆盖运行中的二进制会 `ETXTBSY`）。装新产物 + 重启就是这个项目的日常。
- 编辑 `/etc/systemd/system/airsand.service.d/box.conf`、`/etc/airsane/*.conf`。改前先读回现值，改完贴 diff。
  `ExecStart=` **不能追加**：drop-in 里写一行 `ExecStart=` 是替换整条，所以必须留一行空的 `ExecStart=`
  再重复包给的每个参数（见 `packaging/README.Debian`）。
- 动纸的扫描和打印测试页。**不必先请求，但必须在回复里说这一趟要过玻璃**，并且别一次扫一堆——
  每趟都要拿到能比的东西（尺寸、字节、日志行）才算这一趟值得。

仍然单独批准，一句长期批准不覆盖它们（这些会弄掉回滚的路或弄僵盒子）：

- 弄掉回滚的路。C++ 那份**不在** `/usr/local/bin/airsaned`——那里、`/usr/bin`、`/usr/sbin` 都没有它，
  它也从来没有 dpkg 记录；编译产物是 `/root/AirSane-master/build/airsaned`（348,912 B），旁边放着它的
  `airsaned.service`。Rust 这边的回滚是 `/root/airsand_0.2.0_armhf.deb`、`/root/airsand_0.2.1_armhf.deb`
  和手装的 `/usr/local/bin/airsand`。所以 `dpkg -r airsand`、删 `/root` 下这些、`apt remove airsaned`
  都要单独批。
- 重启整机、`ip -6 addr add/del` on `wlan0`、给打印机做 USB reset、发布第二条 `_uscan`
  记录、在 `:8090` 上绑第二个监听。
- `enable --now airsaned`、`mask` 任何单元。
- `systemctl kill -TERM`/`kill -KILL`：停服务走 `restart`，别绕过 `ExecStop`。

`scripts/deploy.sh install` 仍然 exit 3，而且这是对的：没有任何东西通过那个脚本安装。跑在跑的是
`dpkg` 装的 `packaging/airsand.service`（0.2.1 起），`scripts/airsand.service` 是给没有包的盒子手抄用的。

## The box

- `root@192.168.1.100`, taken from `.deploy.env` as `DEPLOY_HOST`; always `ssh -o
  BatchMode=yes`. Never ask for, accept, or type an SSH password — key auth or stop.
- Ubuntu 20.04, armv7l, glibc 2.31, 4 cores, 931 MB RAM, 6.6 GB root. If cargo does run
  there, `-j2`: four parallel `rustc` reach the OOM killer and look like a broken build.
- Stage test binaries under `/var/tmp`, never `/tmp`: on this box `/tmp` is a 466 MB tmpfs, so it is
  RAM, and 2026-12-28 found it 97% full (15 MB free) with old `atNN` scratch directories and the ARM
  suites failing with `No space left on device` — which is a disk fact, not a code fact.
- Sources at `/opt/airsane-src`. What serves `:8090` is `/usr/bin/airsand` — the **packaged** binary
  since 0.2.1 — started by `airsand.service`; read its log with `journalctl -u airsand`, and check
  which bytes are actually running with `ls -l /proc/$(systemctl show -p MainPID --value airsand)/exe`.
  `/usr/local/bin/airsand` is the 0.2.0-era hand install, now
  nothing but a rollback copy. The older hand-run arrangement (`staging/airsand-<HHMMSS>` under
  `setsid bash run.sh`, logging to `/tmp/airsand-8091.log`) is retired — nothing listens on `:8091`
  any more.
- Do not compile there. Build here: `./scripts/cross.sh`, `--tests` for the ARM test
  binaries, `push` to stage one on the box without restarting anything. The ARM test binaries carry
  the Windows build paths baked in (`env!`), so running them on the box is an arrangement, not a
  `cargo test`; `DEPLOY.md` ("0.2.1") has the two faked names and the `PATH` it needs. The box build is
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
- `airsane-log::record` does no I/O and calls nothing while it holds its lock. That is a
  contract, not a style: the panic hook in `crates/airsand/src/panics.rs` logs through it, and a
  hook that blocks on a lock its own unwinding thread holds is an `abort()` instead of a report.
  Keep the critical section to the compare, the `push_back`, and the `pop_front` loop.
- Don't run `cargo fmt` across a crate; edit what the change needs and leave the rest.
- `./scripts/cross.sh --tests` overwrites `target/armv7-unknown-linux-gnueabihf/release/airsand` with a
  **stub-carrying** binary. Run a plain `./scripts/cross.sh` before `package.sh` after any `--tests`;
  `package.sh`'s stub grep is the check that catches it, and a stub in a release binary would be worse
  than the version mismatch it takes to fix.
- Commit messages: one imperative line saying why, then the measurement or the failure that
  justifies it. `git log` is the style guide.
