# Changelog

Every entry is what was **measured**, not what was intended. `DEPLOY.md` carries the full
acceptance record; this file is the short version, newest first.

## 0.2.6 — 2026-12-31

macOS is now a supported runtime alongside Linux: SANE remains isolated in child processes,
Bonjour publishes scanner discovery, IOKit watches USB changes with a polling fallback, and
`getifaddrs` keeps `local on` access rules current. Standalone macOS defaults use port 8090;
launchd setup is documented under `packaging/macos`.

- Homebrew SANE library lookup covers Apple Silicon and Intel prefixes.
- Validation: workspace stub tests pass and Apple Silicon `cargo check --workspace --tests`
  passes. Native macOS CI is the link-and-run check; no scanner hardware result is claimed.

## 0.2.5 — 2026-12-29

业主看图定了答案：`3_old_both`（先 2 % 拉伸再切）才是最终效果，只勾阈值那版「差别依然大」——
**发虚就是笔画变细**，0.2.4 按上游链序把拉伸从阈值面前撤走是方向反了，那条门控整个撤回。

- **`curve: has(Filter::MoreContrast)`**：拉伸只跟着「高对比度」的勾选走，同时勾阈值不再被掐。
  只勾高对比度、只勾阈值两条路与 0.2.3 完全一致，变的只有「两个都勾」。测试改名
  `more_contrast_still_thickens_the_strokes_under_a_cut`：断言两版输出不同，且拉伸后的中音
  落进墨里（`[0,0,0,0,255,255]` 对纯切的 `[0,0,0,255,255,255]`）。
- **同 raw 对数（不过玻璃，spool 里 09:58:24 那张 A4 raw 直接重渲染）**：线上「阈值+高对比度」
  ink **7.99 %** / col-of-ink 25.99 %，只勾阈值 6.18 % / 36.90 %，业主配方的 IM 参照
  8.79 % / 32.03 %。**我们的公式在真 raw 上 = 7.99 % / 25.98 %，与 daemon 逐位吻合**——
  差距全在参照的输入：参照吃的是 q90 JPEG，同一公式喂 JPEG 比喂 raw 多 **1.38 ink / 7.65 col**
  （拉伸把切点推到直方图悬崖上，JPEG 抖动翻进墨的正是淡青晕点）。等输入比，我们的配方不低于他的。
- **维度之谜**：0.2.4 的图 850×1170、0.2.5 的 826×1168，不是版本改了几何，是两张 raw——
  探针 POST 不带几何 → 整玻璃 850×1170，09:58:24 带几何的 UI 预览 → A4 826×1168 覆盖了它。
  `git diff` 里 0.2.5 只动 `curve` 与那条测试。
- **UI 默认 `filters: []`**（`api.rs:243`）：这个样子要同时勾两个框，正是平时的勾法。
- Bytes：`dist/airsand_0.2.5_armhf.deb` **1,806,224 B**（sha256 `23e9d259…`），二进制
  **3,352,740 B**，`index-rmOsLfpJ.js` 806,139 B、md5 `2c031665…` = 包内 = 本机。
  10:05:55 installed、MainPID **26916**、`NRestarts` **0**、libsane **0**；sampler 新进程
  7 行平的（`fd=9 task=7 rss≈5.7 MB err=0`）。

Verification: host `cargo test --workspace --features airsane-sane/stub,airsand/stub` **456 / 0**
（与 0.2.4 持平：门控那条是改名，不是增删）。

## 0.2.4 — 2026-12-29

抽屉能走到状态页了（#113），阈值不再被前置的那 2 % 拉伸搅动（#85）。#85 这一趟先通读了 scanservjs 的
server 源码，结论是**式子我们一字不差**，差别在他怎么拼命令。

- **他的 more-contrast 落在阈值之后，所以等于没做。** `config.js:76-96` 是一个有序列表
  （auto-contrast、auto-level、threshold、blur、more-contrast），`filter-builder.js` 按列表顺序拼被勾选的
  片段，于是 `+contrast +contrast +contrast` 排在 `-channel RGB -threshold 80%` 后面——推不动任何像素。
  盒子上 IM 6.9.10-23 实测：只切 与 切后再 `+contrast ×3`，**ink 21.21 % / col-of-ink 82.66 % / grey 3.3 %
  三数完全相同**。我们把这条拉伸合成进每通道表、放在切之前，同一张彩页 **ink 24.23 %**（多的 3 个点是白纸
  被拉进墨里），色调占比几乎不变（83.42 %）：那 3 个点就是「发虚」的另一半。
- **改一行，不是第十版阈值。** `Pipe::new` 的 `curve` 变成 `has(MoreContrast) && !has(Threshold)`，
  等价于把他的链序搬进我们结构化的管线；只影响"阈值 + 高对比度同时勾"。只勾高对比度仍是已通过的 2 % 拉伸，
  只勾阈值仍是上游每通道切（那条保色测试不动）。顺带排掉第二个怀疑：他的 4 张成品 `identify` 全是
  `sf=1x1,1x1,1x1`（4:4:4），和我们的 q90 预览一样——色度抽样从来不是"他好看"的那一半。
- **过玻璃那一张对上了（#114）。** 一次 preview、同一张留下的 raw 上重渲染：只勾阈值 与
  阈值+高对比度 **是同一份字节**（`c67b6a57eed7…`，365,217 B；ink 5.97 %、col-of-ink 36.96 %、
  grey 1.2 %），而 0.2.3 的先拉再切在同一页上是 **ink 9.94 %**（多的 3.97 个点是白纸进墨）、
  色调占比不变。彩页上量的那 3 个点，在真页上是 4 个。
- **`/status` 从抽屉里能走过去了。** `Navigation.vue` 加一项，`window.location.href = 'status'`，
  **相对**写法：hash 路由把文档路径留在壳自己的目录，而 `App.vue` 的主题 cookie 是 `path=/`。
  三个 locale 键，其余 19 个 locale 落 `fallbackLocale`。验收靠 `client.rs:38-64` 的每请求 `fs::read` +
  `no-store`，**不重启**就能看效果。
- **Bytes。** `dist/airsand_0.2.4_armhf.deb` **1,806,872 B**（sha256 `0bb589ab…`），`/usr/bin/airsand`
  **3,352,932 B**（0.2.3 是 3,352,884）。09:39:10 upgrade、09:39:16 起新进程：`Version: 0.2.4`、
  `/api/v1/context` → `"airsand 0.2.4"`、`/` 引用 `index-B6Cu2qef.js`（md5 `474e6ff9…` = 包内 = 本机所建）、
  本机 LAN `/status` **200 / 3,459 B / 0.034 s**、MainPID **17069**、`NRestarts` **0**、
  `grep -c libsane /proc/17069/maps` **0**。**#113 手装留下的 `index-YJ5ZERrp.js` 已删**，
  ui 字节与包不再分叉。
- **一台会吞文档的机器。** `dpkg -V airsand` 报 `??5??????` 两条：`/etc/dpkg/dpkg.cfg.d/excludes` 里
  `path-exclude=/usr/share/doc/*`，只放行 `copyright` 与 `changelog.Debian.*`——所以 `README.Debian` 和
  **`ui-license.txt`（致谢那份）在这台盒子上永远装不上**，包本身没问题（`dpkg-deb -x` 出来的 md5 与
  md5sums 逐条相同）。要让它落地得把这两份挪出 `/usr/share/doc`，记在 DEPLOY，没在这趟做。
- **#9 起量。** `/var/tmp/leak-probe.sh` 每 600 s 记 `pid/fd/task/rss/sons/libsane/escl/err`；基线
  `fd=17 task=11 rss=5636KB`，几分钟后手量 `fd=9`——不是单调涨。跑满一天再判（拔线两趟 #44 已过）。

Verification: host `cargo test --workspace --features airsane-sane/stub,airsand/stub` **456 / 0**
（0.2.3 是 455，+1 正是新加的 `more_contrast_stops_moving_pixels_once_a_cut_is_asked`），
`airsane-encode` **100 / 0**。ARM 的 16 个 suite 这趟没在盒子重跑，交给 CI：改动只有那条门控加一条测试，
没有新的 fork/线程面。

## 0.2.3 — 2026-12-28

Two things the ring started paying for: it made the box's own noise readable, and one of those
lines was a sentence that should not have been written. #109 stops the daemon from reloading on a
kernel notification whose address set did not move; #110 gives the status page an address of its
own, because `/log`'s way back said `/` and `/` belongs to the front end.

- **A notification is a reason to look, not an answer.** `addresses.rs` drained the netlink socket
  and re-read the files on whatever arrived, but `RTM_NEWADDR` also fires to *refresh the lifetime*
  of an address nothing else touched. Measured on the live 0.2.2: **25** reloads between 18:29 and
  20:12, including a ten-minute window (19:57:23–20:07:24) that did **5** while 26 samples of the
  global-address set hashed to one value. Reproduced on demand with
  `ip addr change 203.0.113.7/32 dev lo valid_lft 600 preferred_lft 600`: one notification,
  byte-identical route tables — `digest()` hashes `address/bits/interface`, and only the counted
  columns had moved. The kernel branch now drains, then defers to the same `signature()` the
  polled fallback compares, so the two feeds end at one decision.
- **Measured on the other side of that change** (unstamped build, `0.2.2+fix109`, installed as the
  live service at 20:17:40; window 20:18:17→20:30:34): 20:26:29 a wlan0 lifetime refresh →
  **no reload**; 20:28:17 an address added to a dummy interface → reload at 20:28:18; 20:29:02 an
  explicit `ip addr change` on it, visible in `ip monitor` → **no reload**; 20:29:47 the interface
  deleted → reload at 20:29:48. **2** reloads in 12 minutes, each one second after a real change,
  against 5 in the old bytes' quiet ten. Two things this window does *not* prove, said here rather
  than found later: only **one** unchanged-set notification fell inside it (20:26:29) — the first
  eight minutes were silent, so the five-to-zero comparison leans on the control counts, not on a
  busy ten minutes — and `lo` cannot carry the genuine-change leg, because `local_networks()` never
  sees it (loopback comes from the hardcoded `loopback()` pair), which is why that leg used a dummy
  interface. `DEPLOY.md` records it, and the reason a second instance on `:8091` was abandoned
  mid-measurement: it fought the live daemon for the L3210 and filled the journal with `SANE error 9`
  (#34).
- **`/status` is the status page's own address.** Measured over the live service before the change:
  `/` **200 / 686 B** (`<div id="app">`, the Vue shell), `/eSCL` 200 / 3,456 B
  (`<title>AirScand status</title>`), `/log` 200 / 3,231 B, `/admin` and `/status` **404** — and the
  front end links to the status page nowhere and routes it nowhere, so `href="/"` left the daemon's
  page for the scan page. The fix is a bare daemon route rather than a pointer at a scanner's mount,
  which also closes the case #110 found next to it: with no scanner attached the mount table is empty,
  `/eSCL` is a 404, and the status page was unreachable at all. Now `/status` answers 200 with
  `No scanner is connected.`, non-`GET` answers 405 like `/log`, and every same-origin href on both
  pages is asserted to answer 200 through an installed front end. `/status` keeps one `href="/"`:
  its label is *The scan page*, and that is what it is.
- **Bytes.** `dist/airsand_0.2.3_armhf.deb` is **1,806,174 B** (sha256 `fd0fff98…`) carrying
  `/usr/bin/airsand` at **3,352,884 B** — **32 B smaller** than 0.2.2's 3,352,916, a route added and
  an `href` swapped. `package.sh` reported 4,484 KiB staged, 14 files, from a plain `cross.sh` (no
  `--tests`, so no stub). Installed 20:45:56: `dpkg -s` → `Version: 0.2.3`,
  `/api/v1/system` → `"airsand 0.2.3"`, MainPID **22428** with `/proc/…/exe` → `/usr/bin/airsand`,
  `NRestarts` **0**, `grep -c libsane /proc/22428/maps` **0**, `scanners: 1`.
  Stamping came after measuring, per 0.2.2's own rule, so the version string names one binary.

Verification: host `cargo test --workspace --features airsane-sane/stub,airsand/stub` **455 / 0**
(452 at 0.2.2, +3 = the `compare` case in `addresses.rs` and the two `server.rs` route tests);
plain `cargo test --workspace` **444 / 0** — the 11-test difference is the `stub`-gated suites, which
do not build without the feature, so a run without it is not a regression. `airsane-config` 47 / 0,
`airsane-escl` 240 / 0, `airsand` main 8 / 0. The ARM suites were run afterwards on the box (#111,
closed): 16 suites, **506 / 0** — and it is not the same suite set, because the 51-test gap is
`cfg(unix)`: the four `airsand/tests/` files carry `#![cfg(all(unix, feature = "stub"))]`, so the
vanishing-device, cancel and reload-gate suites are **only ever** run there. See DEPLOY ("#111").
The same 16 suites now also run on every push and PR under `qemu-user` on an arm64 runner (#112,
`.github/workflows/armv7-tests.yml`), and that run reproduces the box **506 / 0** suite for suite,
so the hand run on the box is no longer the only ARM measurement this line has. See DEPLOY ("#112").
What this line still does not claim: the *cause* of the box's address churn — RA or a modem reconnect —
is untouched, #109 stops the reload and not the notification.

## 0.2.2 — 2026-12-28

A release for one sentence: *`journalctl -u airsand` is the truth, and it needs a shell on the box.*
The person standing next to the L3210 has a phone. So every line this process writes to stderr is now
also kept in the last 64 kB of it, and the status page prints it. `stderr` did not change by one byte —
it is still the journal, and still the only place the libsane child can be heard from after
`kill -9`.

- **`crates/airsane-log`: a ring, not a log file.** `LINES = 512` is the cap that protects the page,
  `BYTES = 64 * 1024` the cap that protects the box (measured `VmRSS` before this crate: 5,136 kB),
  `LINE_BYTES = 512` clipped on a character boundary because the long lines are the CJK ones. A repeat
  of the identical text becomes `×N` at the newest time rather than another row: a refused peer writes
  one line per accepted socket, before any request is read. `record` does no I/O and calls nothing
  under its lock — the panic hook logs through it, and a hook that blocks on a lock its own unwinding
  thread holds is an `abort()` instead of a report.
- **126 call sites converted, byte-identically.** `logln!("{peer}: {reason}")` produces exactly the
  line `eprintln!("airsand: {peer}: {reason}")` produced a minute before, which is the whole audit:
  the journal after this install carries the same sentences as before it, and no `airsand: airsand:`.
  23 of the 149 prefixed sites stay `eprintln!` on purpose — 18 in `main.rs`'s CLI and probe paths
  (they answer the terminal that ran `airsand --list`) and 5 in `child.rs`/`worker.rs`, which run
  after `fork`, where a ring copy would be a copy of the parent's lines and nothing else. **Measured
  as a construction fact, not a hardware one**: the child's `without answering a request` line counted
  **0** in both sinks on the one real job, because that child answered.
- **The page, and `/log`.** The status page prints 8 lines; `/log` prints up to 512 and says
  `The newest 512 of 512 kept. 393 older lines no longer fit.` Filled on the box with 900 tickets
  carrying distinct bogus formats, then counted in the HTML: index **8** rows, `/log` **512** rows.
  Both pages still have **0** occurrences of `<script` (this page is allowed no JS at all, so the dark
  toggle is a link and a cookie, `#91`), `/LOG` is `404`, a non-`GET` is `405`, and both carry
  `Cache-Control: no-store`. The access gate is decided at `accept`, before a request line exists:
  with `203.0.113.99/32` on `lo`, `curl --interface 203.0.113.99 …/log` answered **`code=000`** while
  the ring kept `203.0.113.99: refused by access.conf: no rule covers this address ×21`; the loopback
  control answered 200.
- **A bug the page itself gave away.** It printed `Started at 18:16:15` for a process the kernel
  started at **18:15:51**, and `Running for 10 min 10 s` where the real age was 10 min 34 s: the
  uptime anchor was taken by whoever read the page first, so a daemon nobody looked at for a week
  reports one second. `airsane_log::mark_start()` is now the first statement of `main`, and the page
  reads `Started at 2026-12-28 18:29:10` — equal to `ExecMainStartTimestamp`.
- **What 64 kB costs, measured.** `VmRSS` 5,228 → **5,252 kB (+24 kB)** to go from 9 kept lines to a
  full ring, and 6,044 → **6,048 kB (+4 kB)** to push 900 more lines through a ring that was already
  full: bounded is the word, and after it stops growing is the proof. fds 9 → 12 → 9 across 900
  sequential connections; three `SIGHUP`s left threads at 13 and 300 further tickets took fds back
  down to **17** and held. `NRestarts` 0, `grep -c libsane /proc/6582/maps` **0**, spool
  `/var/lib/airsand/scans` **30 rows** through every batch, 3 `_uscan._tcp` records — a phone needs no
  re-pairing, and the ring is per-process, so what the previous process said lives only in the journal.
- **0.2.2 and not 0.2.1**, deliberately, against this step's own plan line: `CHANGELOG.md` records
  0.2.1 as 1,772,328 B / `2f11e26b…` carrying `/usr/bin/airsand` 3,286,956 B / `efcaec45…`, and those
  bytes are what the box ran from 16:51. One version string naming two binaries is the exact failure
  #100 and #101 exist to prevent. `airsand_0.2.2_armhf.deb` is 1,806,424 B (sha256 `22ab938a…`,
  identical inside the box) carrying `/usr/bin/airsand` at 3,352,916 B (sha256 `66820696…`,
  **+65,960 B** over 0.2.1); `package.sh` reported 4,484 KiB staged, 14 files, `md5sums` 9 entries.
  Getting there included my own mistake: the first `package.sh` run, before the stamp, wrote the ring
  build *as* 0.2.1 and overwrote `dist/`; the published bytes came back from the box and verified
  `2f11e26b…`, and the mis-stamped scratch copy was deleted so `dist/` names one binary per version again.

Verification: host `cargo test --workspace --features airsane-sane/stub,airsand/stub` **452 / 0**
(`airsane-log` 13 of them, up from 426 at 0.2.1); `cargo test -p airsane-log` **13 / 0**. **The ARM
suites were not run for this version** — deferred on request. #111 was closed later on 0.2.3's bytes
(**506 / 0**, 16 suites), which contain everything 0.2.2 had and more, so the gap that run was for is
paid; but 0.2.2's own binary stays the one release of this line never measured on ARM binaries
(`DEPLOY.md`, "#111"). Two plan assumptions died to measurement and are recorded where they bit:
900 `<NotAScanJob/>` tickets fill nothing (all `423`, and `refused()` deliberately does not log a
device that is busy — that is a design fact, not a gap), and with `--client-dir` installed `/` is the
Vue app shell, so every page check is against `/eSCL`.

## 0.2.1 — 2026-12-28

A release for the difference between *installed* and *true*. `0.2.0` was packaged, published and
`dpkg -i`'d, and two things were still wrong about it: the box answered `airsand 0.2.0` while serving
`dd9fc1f7` (`#88`'s bytes, hand-installed at 16:20), and the unit that started it was the hand copy in
`/etc/systemd/system` — a unit in `/etc` outranks the packaged one, so `dpkg -i` had changed nothing
about what serves `:8090`. The 0.2.0 notes were a claim about bytes nobody executed.

- **The running artifact is the released artifact.** `Cargo.toml:14` and `ui/package.json:3` say
  **0.2.1**; `/api/v1/system` prints `CARGO_PKG_VERSION` (`api.rs:260`), so there is still no
  `--version` and still no `build.rs`. `airsand_0.2.1_armhf.deb` is 1,772,328 B
  (sha256 `2f11e26b89cd1beb8ac27654f176f31fabb2a14599b374c548cd2d30672d6dcb`) carrying
  `/usr/bin/airsand` at 3,286,956 B (sha256 `efcaec45c4f6e5f18675be6537ac050fae222947e1ee84fb3d481caf2341c58e`);
  `dpkg -i` at 16:51:54 → `status installed airsand:armhf 0.2.1` at 16:52:00.
- **The package owns the unit now.** `packaging/airsand.service` is what runs; the hand copy was
  *renamed* — not deleted — to `/root/airsand.service.hand-copy-165153` and this box's own policy moved
  to `/etc/systemd/system/airsand.service.d/box.conf`. `ExecStart=` cannot be appended to, so that
  drop-in clears the line and repeats every packaged argument before adding `--keep-days=0`;
  `packaging/README.Debian` says so with the worked file. Moving the unit left
  `multi-user.target.wants/airsand.service` pointing at a file that was gone, and `disable` + `enable`
  relinked it to `/lib/systemd/system/airsand.service` — which is what `ls -l` answers now.
- **`--icon=` was the redundant flag**, and that is a measurement rather than an assumption:
  `/etc/airsane/Gnome-scanner.png` belongs to no package, and `/etc/airsane/options.conf` already says
  `icon Gnome-scanner.png` — a slash-less name is read against that file's own directory
  (`options_file.rs:196-205`). `/eSCL/ScannerIcon` gave **48,698 B / sha `fa927b684be353d9` with the
  flag and the same 48,698 B / `fa927b684be353d9` without it**, so the packaged line drops it and the
  icon stays.
- **`/settings` being `404` is correct**, so the 0.1.1 and 0.1.0 promises of an SPA fallback are
  withdrawn rather than fixed: `ui/src/main.js` builds its router with `createWebHashHistory`, the top
  bar's 设置 sends the browser to `/#/settings`, and no navigation the page can make asks the server
  for `/settings`. A real path that is not a file under `--client-dir` is a mistake worth showing.
  Pinned by `a_deep_link_is_not_the_app` and said in the module doc
  (`crates/airsane-escl/src/client.rs`) so it does not come back as a todo.

Serving as `/usr/bin/airsand`, MainPID 28018, across both the install and the unit switch:
`NRestarts` **0**, `grep -c libsane /proc/28018/maps` = **0**, 7 threads, 9 fds, `VmRSS` 5,136 kB,
`/api/v1/system` → `"airsand 0.2.1"`, bundle `assets/index-DtV5vuhV.js` owned `root:root` (the
`tar --owner=0` fix doing its job), spool 30 rows / 37 MB unchanged, 3 `_uscan._tcp` records, and
`/` `/eSCL` `/eSCL/ScannerCapabilities` `/api/v1/context` `/api/v1/files` all `200` with `/settings`
`404`. `dpkg -V airsand` names only the two `/usr/share/doc` files this box's `path-exclude` keeps off
disk. One journal line during the switch is worth knowing, and cost nothing:
`airsand.service: Current command vanished from the unit file, execution of the command list won't be
resumed` — systemd noticed the `/etc` file move out from under the running unit; it restarted nothing.

Verification: host `cargo test --workspace --features airsane-sane/stub,airsand/stub` **426 / 0**
(`airsane_escl` 226 — 225 plus the new one, `airsane_encode` 99, `airsane_config` 47, `airsane_sane` 32,
`airsane_sys` 6, `airsand` 6, `airsane_mdns` 3, the stub suites 1/1/2/3; the four device suites are
unix-only and answer 0 on Windows). The same sources as ARM binaries on the box, staged in
`/var/tmp/at021`, 15 suites **476 / 0**: `scan_path` 24, `child` 11, `lost_device` 6, `airsane_config` 49,
`airsand` 6, `airsane_escl` 226, `airsane_encode` 99, `airsane_sane` 34, `airsane_mdns` 5,
`airsane_sys` 6, `reload_gate` 3, `stub_scan` 3, `stub_drop` 2, `stub_cancel` 1, `stub_disconnect` 1.
Getting them to run needed the two baked Windows names faked again — `DEPLOY.md` has recorded that trap
twice and it still took a first pass of 39 "failures" that were setup, not code — and a change of
directory: the first push failed with `No space left on device`, because `/tmp` on this box is a
466 MB tmpfs (so: RAM) and my own older scratch had it at 97%. `AGENTS.md` now says stage under
`/var/tmp`. `NRestarts` stayed 0 and `/api/v1/system` still answered `airsand 0.2.1` with all of that
running, which is the point of the test suite being on the box rather than only off it.

Open, unchanged by this release: `POST /api/v1/files/{name}/actions/{action}` is still `501`, the
per-channel threshold fringes cyan on neutral strokes (`#85`), and the unplug test still owes a
day-long poll (`#9`). `README.md:91`'s "8090 belongs to the C++ daemon" and the whole of `ROADMAP.md`
are stale in ways this release does not touch.

## 0.2.0 — 2026-12-28

Third packaged release and the first one really installed: `dpkg -i airsand_0.2.0_armhf.deb`
(1,772,338 B, sha256 `7f9bbe92de32336bab56d99003165326fcd674d55f283d338b384ba4304ee84a`),
30 commits and 66 files over `v0.1.1`, armhf as before because that is what this box executes.
Installing it is what paid for two fixes: the `md5sums` control file was unreadable by `dpkg -V`
because the build machine's `md5sum` writes a binary-mode marker (`DEPLOY.md`), and the packaged
`README.Debian` now says that removing the package stops whichever `airsand.service` is answering,
because a maintainer script speaks to the unit *name* and both files share it.

What 0.1.1 left as two jobs, this closes as one:

- **The built-in scan form is gone** (`#89`): `page.rs` (953 lines), both templates and
  `assets/scan.css` (386) out, `askama` out. `status.rs` is the only HTML the daemon writes and
  `/` belongs to the front end — a box with nothing at `--client-dir` gets the status page there,
  so "is it up" never depends on the front end. `form.rs` 735 → 118 lines, 48 locale keys → 12.
- **One command installs the page** (`#90`): `package.sh --all` runs `ui.sh` and `cross.sh` and the
  deb carries `/usr/bin/airsand` plus `/usr/share/airsand/ui` under a unit of its own that names
  `--client-dir=`. Six hand-pushes had left that tree owned by the build machine's Windows uid;
  `tar` now forces `--owner=0 --group=0 --numeric-owner`.
- **The status page answers for its own scheme** (`#91`): two links and no script, `?theme=` read as
  a *command* — 302 plus `Set-Cookie: airsand-theme`, `Path=/; Max-Age=31536000; SameSite=Lax` — with
  the cookie over the browser and the light rules always first, so a browser that drops `@media`
  cannot be handed white text on white. The front end writes the same cookie from its resolved theme,
  which is what makes the two pages agree instead of each following its own source.
- **The OCR child gives cores back** (`#81`): `OMP_THREAD_LIMIT=2` on the spawn, said out loud on the
  About page. Measured on one kept page: the shipped `chi_sim+eng` pair costs 202.9 s left alone and
  202.5 s capped — it only ever wants 1.82 cores, so two trims the peaks and pays nothing, where one
  would cost 360.7 s for bytes `pdftotext` cannot tell apart. A daemon-spawned child, sampled over
  two sheets: `nlwp` peaked at 2, `environ` carried the limit, and the pass took 109 s *with another
  tesseract fighting it* against 114 s quiet — the flat curve is the whole point.
- **A panic cannot strand a device or half-send a response** (`#82`), and a device somebody else is
  holding gets one spend window per cooldown rather than one per ticket.
- **Retention is a switch that prints what it will do** (`--keep-days`, `--keep-mb`), which is how the
  old scanservjs output moved into the spool and how scanservjs itself was retired: `stop` and
  `disable`, binary left on disk, `:8090` answered alone.
- The five filters run over the encoder's rows rather than asking the box for ImageMagick (`#58`),
  the threshold keeps its colour at upstream's per-channel cut and 高对比度 is the page's own 2%
  stretch (`#84`), and a filter change re-renders the preview instead of costing another sheet (`#83`).

Closed after the tag, on the box: `#46` was never a freeze waiting for a hand — an address event
re-reads `access.conf` on the same socket, measured at **1 s** (a client at a new `fd00:26::1` was
refused three times at 16:07:19 and answered `200` after the 16:07:20 reload, with `fd 3` the same
inode throughout). What is true instead is narrower: `local on *` only ever means the networks the
box is on. `DEPLOY.md` has the transcript and the half that stays offline-tested.

`#88`, also closed after the tag and this one needed code: a kept page that was deleted left no
address behind, because a `Request` never carried one. `Conn` now takes the peer off its socket and
every route that changes the spool prints it —
`airsand: 192.168.1.36: deleted probe-88.jpg (448333 B) from the spool` — measured on the box over
IPv4 and, from the same machine's temporary address, over IPv6. An address rather than a name,
because nothing here logs in. What the box serves is now `dd9fc1f7` (3,287,004 B, post-`0.2.0`
sources), not the `04913ee2…` the paragraph below recorded; the tagged artifact is untouched.

Open, said rather than hidden: the per-channel threshold fringes cyan on neutral strokes (`#85`),
the unplug test still owes a day-long poll (`#9`), and there
is no `--version` — `/api/v1/system` says `airsand 0.2.0` and an artifact's identity is its sha256.

Verification: host `cargo test --workspace` **412 / 0**, and the same suites as ARM binaries on the
box (`/tmp/at99`, `--test-threads=2`): `airsane_escl` 223, `scan_path` 24, `child` 11, `lost_device` 6,
`reload_gate` 3 — 0 failed. Serving as `/usr/local/bin/airsand`, 3,286,300 B, sha256 `04913ee2…`,
byte-identical to the `/usr/bin/airsand` this package installs: MainPID 6047, `NRestarts` 0,
`grep -c libsane /proc/6047/maps` = 0, RSS 5,020 kB over 7 threads, 1 scanner on `:8090`, spool
30 rows / 37 MB, UI bundle `assets/index-Do6ELXLo.js`, and `/api/v1/context` printing
`Found /usr/bin/tesseract (-l chi_sim+eng, OMP_THREAD_LIMIT=2)`. `dpkg -V airsand` names only the two
`/usr/share/doc` files this box's `path-exclude` keeps off disk. `README.zh-CN.md` is the Chinese
mirror; the English file stays authoritative for numbers and wording.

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

Still not working, still said rather than hidden: no filters (`#58`), no OCR (`#59`), ~~a deep link
like `/settings` is `404` until the SPA fallback lands~~ *(retracted in 0.2.1 without a fix: the front
end routes on the hash, so that path is never asked for, and `404` is the right answer to it)*,
`access.conf`'s local networks are frozen at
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
  404s until the SPA fallback lands. *(0.2.1: there is no fallback coming — the front end routes on the
  hash, so `/settings` is a path nobody asks for and `404` is the honest answer.)*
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
