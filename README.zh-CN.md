# airsane-rs — 用 Rust 将仅支持 USB 的扫描仪接入网络（eSCL / AirScan）

[![armv7 测试](https://github.com/blutterz/airsane-rs/actions/workflows/armv7-tests.yml/badge.svg?branch=main)](https://github.com/blutterz/airsane-rs/actions/workflows/armv7-tests.yml)
[![macOS 测试](https://github.com/blutterz/airsane-rs/actions/workflows/macos-tests.yml/badge.svg?branch=main)](https://github.com/blutterz/airsane-rs/actions/workflows/macos-tests.yml)
[![Release](https://img.shields.io/github/v/release/blutterz/airsane-rs)](https://github.com/blutterz/airsane-rs/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

[English](README.md)

**airsane-rs** 是一个 SANE 到 eSCL（AirScan）的桥接服务，思路来自
[AirSane](https://github.com/SimulPiscator/AirSane)。它通过局域网共享 USB
扫描仪，让支持 eSCL 的客户端发现并使用扫描仪。服务可运行于 Linux 和 macOS，
支持 IPv4 与 IPv6，并将扫描仪后端隔离在网络服务进程之外。

## 为什么要做这个项目

SANE 后端是原生代码；设备断开或无响应时，后端可能发生故障。如果后端运行在网络
守护进程内部，后端崩溃就可能让所有客户端都失去服务。airsane-rs 为每台设备使用
独立的子进程处理 SANE 操作：

```text
airsand（HTTP 与 eSCL）       子进程（SANE 后端）
┌──────────────────────┐      ┌──────────────────────────┐
│ 请求、作业状态、留存  │ 管道 │ 设备选项与扫描           │
│ 与响应               │◀────▶│ dlopen 加载 libsane      │
└──────────────────────┘      └──────────────────────────┘
```

服务进程本身不会加载 `libsane`；设备枚举、选项读取和扫描数据都经过进程边界传递。
后端或扫描仪出错时，受影响的是对应的子进程和作业，不应因此拖垮网络服务。子进程还会
监视控制管道；守护进程退出后，子进程也会退出。

## 功能

- 通过 HTTP 提供 eSCL / AirScan，支持 IPv4 和 IPv6。
- Linux 使用 Avahi、macOS 使用 Bonjour 发布扫描仪服务。
- 将 SANE 后端隔离在子进程中，并监视设备变化。
- 支持 JPEG、PNG、PDF、TIFF、批量扫描和 Web 界面。
- 支持逐设备选项与访问规则。
- 界面提供简体中文和英文。

## 客户端支持

| 平台 | 扫描入口 |
| --- | --- |
| iPhone / iPad | 备忘录、文件，或使用系统 eSCL 支持的第三方扫描 App。 |
| Android | 支持 eSCL / AirScan 的扫描 App。 |
| Windows | “Windows 传真和扫描”或“扫描仪”应用。 |
| macOS | “图像捕捉”(Image Capture)。 |

能否自动发现取决于操作系统版本、应用和局域网设置。如果没有自动出现，可以尝试使用
支持通过网络地址添加 eSCL/AirScan 扫描仪的应用。

## 下载

预编译包可在
[GitHub Releases](https://github.com/blutterz/airsane-rs/releases/latest)
下载。0.2.6 版本提供：

- Linux ARMv7 / `armhf`：[`airsand_0.2.6_armhf.deb`](https://github.com/blutterz/airsane-rs/releases/download/v0.2.6/airsand_0.2.6_armhf.deb)
- macOS Intel 与 Apple Silicon 通用版：[`airsand_0.2.6_macos_universal.tar.gz`](https://github.com/blutterz/airsane-rs/releases/download/v0.2.6/airsand_0.2.6_macos_universal.tar.gz)
- 仅适用于 Apple Silicon 的 macOS 版：[`airsand_0.2.6_macos_arm64.tar.gz`](https://github.com/blutterz/airsane-rs/releases/download/v0.2.6/airsand_0.2.6_macos_arm64.tar.gz)

macOS 安装和 launchd 配置请见
[`packaging/macos/README.md`](packaging/macos/README.md)。Linux 安装说明包含在
Debian 包内的 `README.Debian` 中。

## 构建与运行

构建需要 Rust 1.100.1 或更新版本。SANE 在运行时加载，因此构建时不需要 SANE
头文件。运行时需要兼容的 SANE 库和后端；macOS 可通过
`brew install sane-backends` 安装。

```sh
cargo build --release
cargo test --workspace --features airsane-sane/stub,airsand/stub -- --test-threads=1
```

Stub 测试不需要扫描仪。要查看或扫描设备，请使用该设备的 SANE 名称：

```sh
./target/release/airsand --list
./target/release/airsand --dump-options="epsonscan2:EPSON L3210 Series"
./target/release/airsand --test-scan="epsonscan2:EPSON L3210 Series" > corner.pnm
```

独立运行服务时，请选择一个未被占用的端口。Linux 安装包中的服务使用 `8090` 端口：

```sh
./target/release/airsand --listen-port=8091 --mdns-announce=true
```

选项格式为 `--name=value`。运行 `airsand --help` 查看完整列表。mDNS 公告是可选的；
`--mdns-dump` 只打印服务记录，不会发布。

## 项目结构

| Crate | 用途 |
| --- | --- |
| `airsane-sys` | 运行时加载 SANE、C 类型与状态码。 |
| `airsane-sane` | 设备选项、SANE worker 和子进程协议。 |
| `airsane-escl` | HTTP 服务、eSCL 文档与扫描作业处理。 |
| `airsane-encode` | JPEG、PNG、PDF 和 TIFF 编码。 |
| `airsane-mdns` | 通过 Avahi 或 Bonjour 发布服务。 |
| `airsane-config` | 命令行与配置文件解析。 |
| `airsane-log` | 状态页使用的有界内存日志。 |
| `airsand` | 守护进程可执行程序。 |

版本变化见 [CHANGELOG.md](CHANGELOG.md)；实现细节和实测部署记录见
[DEPLOY.md](DEPLOY.md)。

## 许可

守护进程采用 MIT 许可，见 [LICENSE](LICENSE)。Web 界面是单独的作品，保留在磁盘上，
并使用自己的许可；详见 [`ui/UPSTREAM.md`](ui/UPSTREAM.md)。
