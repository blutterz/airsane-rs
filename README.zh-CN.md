# airsane-rs

[![armv7 测试](https://github.com/blutterz/airsane-rs/actions/workflows/armv7-tests.yml/badge.svg?branch=main)](https://github.com/blutterz/airsane-rs/actions/workflows/armv7-tests.yml)
[![macOS 测试](https://github.com/blutterz/airsane-rs/actions/workflows/macos-tests.yml/badge.svg?branch=main)](https://github.com/blutterz/airsane-rs/actions/workflows/macos-tests.yml)
[![Release](https://img.shields.io/github/v/release/blutterz/airsane-rs)](https://github.com/blutterz/airsane-rs/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

思路来自 [AirSane](https://github.com/SimulPiscator/AirSane)：一座桥，把 SANE 扫描仪接成
**eSCL** 服务，于是 iPhone、Android 或者 Windows 能把一台只有 USB 的扫描仪当成网络扫描仪添加
进来。[English](README.md) 是原始那份，数字和措辞以它为准。

这个思路要解决的是一件具体的事：扫描仪消失的时候——路由器重启、USB 线被拔掉、后端把设备弄丢
了——SANE 后端可能段错误，而 C++ 那个守护进程里后端是跑在**进程内部**的，于是守护进程跟它一起死，
所有客户端都见不到扫描仪，直到有东西把这个服务重启。这里守护进程从不碰后端：

    airsand（只管协议）              每次扫描一个子进程
    ┌──────────────────────┐  fork   ┌──────────────────────────┐
    │ HTTP + eSCL XML      │────────▶│ dlopen libsane, sane_open │
    │ 作业状态、留存        │  管道    │ 选项模型、sane_read       │
    └──────────────────────┘◀────────┴──────────────────────────┘
       分块传图数据，一次 read 一帧

设备死掉，代价是一个作业和一个进程，永远不是服务。子进程还会盯着自己的控制管道看有没有 EOF，
所以守护进程被 `kill -9` 也不会留下一个抱着扫描仪不放的孤儿：子进程看见管道关闭就走。

## 布局

| crate | 职责 |
| --- | --- |
| `airsane-sys` | 运行时 `dlopen` 加载 SANE（Linux `libsane.so`、macOS/Homebrew `libsane`），以及 C 的类型和状态码。没有 `build.rs`、没有链接步骤，所以没装 SANE 的机器照样能构建。 |
| `airsane-sane` | 安全的选项/取值处理、单线程 worker、线格式，以及子进程代理。 |
| `airsane-escl` | HTTP/1.1、eSCL 的那些文档，以及把客户端请求翻译成后端选项。 |
| `airsane-encode` | 把 SANE 栅格一次一行地编成 JPEG/PNG/PDF。 |
| `airsane-mdns` | Linux 通过 Avahi、macOS 通过 Bonjour 发布 `_uscan._tcp` / `_uscans._tcp`。 |
| `airsane-config` | 命令行、`airsane.conf`、`OptionsFile`、`AccessFile`。 |
| `airsane-log` | 把守护进程说过的最后 64 kB 存在 stderr 旁边，供状态页阅读。零依赖、不起线程、不开文件。 |
| `airsand` | 守护进程本身。 |

HTTP、XML、UUIDv5、mDNS 记录、墙钟时刻和那个日志环形缓冲都是手写的，没有当依赖拉进来：第三方
只有 `png`、`jpeg-encoder`、`regex`、`libloading`、`serde_json`、`rust-i18n` 和
`accept-language`。每一条都同时讲 IPv6 和 IPv4。

## 状态

已完成：

- [x] 基于 `dlopen` 的后端访问、选项描述符/取值、跨线程的取消。
- [x] Capabilities、Status、图标和一个调试页——设备相同时，与线上跑的 C++ 守护进程逐字节对拍过。
- [x] 那条进程边界：每台设备一个孩子，两条管道（控制 + 像素），带长度前缀的帧协议，还有一个便于
      fuzz 的线格式模块。
- [x] `ScanSettings` → 后端选项：百分之毫米、页名、`300dpi`、按像素计量的后端，分辨率和模式名都吸附到
      设备实际提供的取值上。
- [x] 一整页走通：`ScanJobs` → 由该设备的 child 持有的作业 → `NextDocument` 流式输出 JPEG、PNG，
      或者把 JPEG 包起来的 PDF。在扫描仪上按要求的尺寸和分辨率验过。
- [x] 后端只活在孩子里：版本号、设备列表、每一套选项模型都是跨过进程边界回答的，所以应答局域网的
      那个进程**完全不映射** `libsane`。
- [x] 这个项目存在理由本身，已经不需要硬件就能测：中途消失的设备只代价掉那一页——之后作业直接答
      404，而不是请客户端继续轮询，扫描仪的状态照旧应答，下一次扫描照旧能用。取消能够打到卡在
      `sane_read` 里的后端。
- [x] `--job-timeout`，上游的 120 秒：一张没人回来取的工票不再占着扫描仪，清扫它的不是自己的线程，
      而是那个本来会被告知"设备忙"的请求。
- [x] 通过 `libavahi-client` 发布 `_uscan._tcp`：用 `dlopen` 打开，只由一个线程驱动。5353 端口归
      avahi-daemon，所以"被找到"意味着请它代为持有这条记录；没有它的盒子照样提供 eSCL。默认关闭，
      因为 C++ 守护进程还占着广播；`--mdns-dump` 只打印公告、不发送。
- [x] macOS 运行支持：SANE 在子进程中从 Homebrew/dyld 路径加载；IOKit 监视 USB 变化（不可用时
      通过隔离的 SANE 设备列表轮询），`getifaddrs` 更新 `local on` 规则，Bonjour 发布扫描仪服务；
      独立运行默认使用 8090 端口。launchd 示例和安装说明见 `packaging/macos`。
- [x] `options.conf`，逐设备：它的图标和公告里的那句备注，灰度/彩色扫描经过的 gamma，以及按上游
      写入顺序写下去的 SANE 选项——在 source 之前、在之后，但绝不覆盖客户端已经要的东西。设备从没
      听说过的键会写进这个作业日志，而不是被悄悄丢掉。

0.1.0 之后陆续交付，每一件都在盒子上量过：编码器里的五个逐行滤镜（`#58`、`#84`），在文件**送达之后**
由一个孩子去读文本层（`#59`——这个孩子现在被要求只拿两个核，因为放任它自己会吃掉四核里的 2.6 个），
TIFF 和格式下拉框里无损的那一半（`#55`、`#72`），多页合并，以及一页一批时落成一行 ZIP（`#57`、`#78`），
平板上的批量扫描——这件事需要照着对话框读协议而不是照着规范读（`#73`、`#76`、`#77`），设备自己的
brightness / contrast / threshold / rotate（`#54`、`#79`、`#80`），顶掉内置表单的 Vue 前端（`#66`–`#68`、
`#89`），两个页面都有 zh-CN 和 en、状态页上那个不依赖 JavaScript 的深浅色切换（`#50`、`#91`），
以及一个把前端和守护进程装在同一步里的 `.deb`（`#90`）；还有 `access.conf` 会在盒子自己的地址一动
就重新读自己，所以新 IPv6 前缀是一秒后被应答，而不是被锁在外面（`#46`）；留存里删掉或改名一页，日志
会说是从哪个地址来的——是地址不是名字，因为这里没有登录（`#88`）；还有一个 `/log` 页，把本进程说过的
最后 64 kB 印在同一个端口上——`journalctl` 仍然是真相，但它需要盒子上有个 shell，而站在打印机旁边的
人只有手机（`#104`–`#108`）。

之后还有两件：那次 `access.conf` 重读现在只在地址集**真的变了**的时候发生，而不是收到任何内核
通知就读一遍——`RTM_NEWADDR` 也会只为刷新 lifetime 而来，而这盒曾为此在十分钟一片安静的时间里
白读 5 次（`#109`）；状态页也终于有了自己的门牌 `/status`，`/log` 的"返回"指的就是它，前端占掉
`/` 之后状态页原本无处可去，而没接任何扫描仪、挂载表是空的时候，也只有它还在应答（`#110`）。

从 0.2.1 起，在这台用来量数的盒子上，**装的那份就是跑的那份**：`/usr/bin/airsand`，由
`/lib/systemd/system/airsand.service` 起动，外加一个只放这台盒子 `--keep-days=0` 的 drop-in。
在那之前，`/etc/systemd/system` 里手抄的那份单元压住了包里那份，所以 `dpkg -i` 对":8090 由谁应答"
没有任何改变——那正是发布说明可以对自己没执行过的字节成立、对一台机器不成立的方式。

前端是当**文件**供的：`--client-dir` 是个目录，路径不在里面就是 `404`，不会回一张 app 壳，
因为前端按 hash 路由——地址栏读的是 `/#/settings`——所以页面能做的任何跳转都不会向服务器要
`/settings`。

还开着的，说清楚而不是藏起来：逐通道切阈值会给中性笔画留下青色边缘（`#85`）；拔线测试还欠一整天的
轮询来证明 fd 和任务数不增长（`#9`）；没有 `--version`——
`--help` 打印可调项，`/api/v1/system` 打印版本，而一个产物的身份就是它的 sha256。

发布说明在 [CHANGELOG.md](CHANGELOG.md)；这套东西怎么对着真实 EPSON L3210 上的真实守护进程测、
以及每一个量出来的数字，在 [DEPLOY.md](DEPLOY.md)。

## 构建与运行

Rust 1.100.1 或更新。SANE 是运行时加载的，所以构建不需要 sane 的头文件；Linux 运行需要
`libsane.so` 和一个后端，macOS 可通过 Homebrew 安装 `sane-backends`。

```sh
cargo build --release
cargo test --workspace --features airsane-sane/stub,airsand/stub   # 不需要硬件

./target/release/airsand --list                # SANE 报出来的设备
./target/release/airsand --dump-options="epsonscan2:EPSON L3210 Series"
./target/release/airsand --test-scan="epsonscan2:EPSON L3210 Series" > corner.pnm
./target/release/airsand --listen-port=8091    # :8090 是在跑的那个服务占着的
./target/release/airsand --mdns-dump           # 打印发现记录，不发送
./target/release/airsand --mdns-announce=true  # 发布它（两条 _uscan 记录意味着每台手机看到两个条目）
```

macOS 安装与 launchd 配置见 [`packaging/macos/README.md`](packaging/macos/README.md)。

每个选项都是 `--name=value`：中间空格会把它们切成两个 token，上游也是这么读的。`--help` 先打印这个
守护进程自己的那张表——与 `airsaned --help` 逐字节对拍过——然后是这个构建额外的那几项。这个构建尚未
起作用的选项会在启动时写到 stderr，但只在你真的输入了它的时候。

`scripts/deploy.sh` 把源码同步到一台 Linux 构建机并在那里执行命令；它拒绝在跑着的 `airsaned.service`
上安装任何东西。

```sh
./scripts/cross.sh                 # armv7 的二进制，在这里用 zig 编
./scripts/ui.sh                    # 前端，在这里用 vite 编
./scripts/package.sh               # -> dist/airsand_<version>_armhf.deb
```

`scripts/package.sh` 在这里把目录树拼好，然后到部署主机上跑 `dpkg-deb --build`——一个 tar 加一条命令，
那里什么都不编译——而且它任何地方都不安装。带 stub 后端的、或者比源码旧的产物，它拒绝打包。

## 许可

MIT。这项工作所对照的上游源码属于 AirSane，但没有链接进任何他们的代码；`ui/` 自带它的许可证并且
留在磁盘上——见 `ui/UPSTREAM.md`。
