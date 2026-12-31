# scanservjs 退役清单

内置扫描页要顶掉 scanservjs，缺的东西全列在这里。每条写清**现状的出处**，
免得下次重新翻代码。顺序在表后面。

现状出处（2026-12-26 23:10 核对，23:50 更新）：**说的是线上 `:8090` 那个二进制**，23:10:34 起是
`staging/airsand-230644`（被它替下的 `airsand-214422` 还在 `staging/`，回滚就是那份 + restart）
——1 整条、2/3/4 三条、13 的切换器都已装上，页面本身的部分是从 `:8090` 读回来的实测：中文页有
`扫描区域`/`上边距 (mm)`/`质量`/`低`，四个框的 `max` 是 L3210 自报的 215.9×297.2，七张纸张圆片
按下去只回填不动灯，`cancel` 的提示跟页面语言。**要动玻璃的两项 23:53 与 23:57 已量完**（越界削到
玻璃、三档字节递减，见 2/4 两行）。拔线不在这一版上重跑：这批改动全在 `airsane-escl`，`airsand`
与 `airsane-sane` 一行未动，而掉线机制在后两层；作业中途 reload 早在 19:29:41 被地址变动撞进一个
146.5 s 的作业里测过了（理由与数字见 `DEPLOY.md` 23:53/23:57 那段）。
14（三栏布局）与 15（下拉框外观）23:50 起也在线上，二进制 `staging/airsand-235006`；
14 那条唯一没验的"浏览器里真点一次纸张圆片"已经做完（见下）。
23:10 之前那页只有 5 个 `<select>`
（Format / Colour / Feeding / Paper / Resolution）加 3 个按钮，零脚本、零数字框；
`index.html`、`scan.html` 里 `<html lang="en">` 写死；`http.rs` 不读
`Accept-Language`，整个 HTTP 层没有 Set-Cookie；`airsane-encode` 只依赖
`png` 与 `jpeg-encoder` 两个纯 Rust crate。

| # | 项目 | 现状 | 还差什么 | 量 | 前置 | 碰盒子 |
|---|---|---|---|---|---|---|
| 1 | i18n zh-CN / en | **已实现**：`locales/airsane.yml`（48 键，14 换上三栏后清掉三条死键，15 加五条人话标签）+ `?lang=` + `Accept-Language` 协商 | 真机验收剩一半：中文页与中英失败提示已实测，iOS/Windows 客户端送什么语言头还没看过；以后每条加字符串都要同时填两张表 | 小 | — | 否 |
| 2 | 扫描区域数值框（上/左边距、宽/高） | **已实现**：`scan.html` 四个 `<input type=number>`（mm，step 0.1）；`form.rs window()` 收到 `Window{left,top,width,height}`，越界**先保边距再削宽/高**回落到玻璃边界，页面回显削完的数；`XOffset/YOffset` 不再是写死的 0 | **已验**（23:53，`235006`）：`Width=400`（`max` 215.9）扫出来是 2550×1417 px @300dpi = **215.9 × 120.0 mm**，削到玻璃而不是出乱尺寸。剩下的只是以后换设备再量一次 | 小 | — | 否（clamp 用设备自报的几何，`glass_px300` 已带 A4 兜底，不需要先读真机边界） |
| 3 | 纸张尺寸预设按钮 | **已实现**：`PaperSize` 不再是 select，9 个纸张名变成 `<input type=submit name=paper>` 小圆片（按玻璃过滤）；按下去只回页面、不动灯（`server.rs scan()` 第一条分支，`jobs.state` 仍 `Idle`），把该纸张的 mm 写进 #2 的四个框 | **已验**：从 :8090 发 `paper=A5+Portrait&Width=210&Height=297` → 回填 `148.0`×`210.0`，`ScannerStatus` 前后都 `Idle`、日志无作业、灯不动。剩下的只是用它扫一趟 | 小 | 2 | 否 |
| 4 | 质量 高/中/低 | **已实现**：`Quality` select（高/中/低 = 90/75/50）→ 工票 `<x:Quality>` → `Settings.quality` → `Wanted.quality` → `Plan.quality` → `jpeg::encode`；没选就没有这个元素，`JPEG_QUALITY=90` 仍是兜底；PNG 无损故不受影响 | **已验**（23:57，同一页同一窗口 210×120 mm，300 dpi，灰度）：三张栅格都是 2480×1417，字节 **484,111 / 214,066 / 108,706** 递减，高∶低 = 4.45∶1。没选时的字节与换掉之前一致仍由测试钉住 | 小 | — | 否 |
| 5 | 亮度 / 对比度 | 完全没有 | 先确认 epsonscan2 在 L3210 上给不给这两个 SANE 选项：给→直通，不给→在 `airsane-encode` 行管线做 LUT（gamma 已在那儿） | 中 | 需先 dump 真机选项表 | 是（扫一趟时顺带） |
| 6 | TIFF 输出 | 无 | 纯 Rust `tiff` 编码器 + `ScannerCapabilities` 的 `DocumentFormat` 照实报 | 中 | 单页可先做，多页要 8 | 验收要 |
| 7 | 批量扫描 UX（多页累积、缩略图、删/转/重扫） | 单作业多页已通（任务 #19，stub 验）；页面一趟一取 | **服务端渲染的页列表**：`job_id` 挂 URL，每行删除/旋转/重扫三个 submit，排序用上移下移按钮；合并下载走 8 或 9 | 大 | 8 | 是 |
| 8 | 作业留存 spool + `/admin/scans` | 无（任务 #12） | 页留存策略、历史列表、下载/删除、磁盘配额 | 大 | 配额要定 | 是 |
| 9 | 多页 PDF / 多页 TIFF 合并 | PDF 单页已有（M4） | 依赖 8 的页存储；PDF 拼页比 TIFF 容易 | 中 | 8、6 | 是 |
| 10 | 滤镜（adaptiveThreshold / descreen / dewarp） | 无 | 页面零脚本，所以**不进浏览器**：在 `airsane-encode` 的行管线上做（gamma 已在那儿）。先做 LUT 级的灰度/二值/去麻点+旋转，`descreen`/`dewarp` 需要整页缓冲，单独再谈 | 中 | 无（`--filter` 走工票同 `Quality`） | 否 |
| 11 | OCR | 无 | `--ocr-child` 子进程隔离 + 旁路 `.txt`；不做可搜索 PDF 文本层 | 大 | 需 `apt install tesseract-ocr tesseract-ocr-chi-sim`（单独批准）+ 量 RSS（盒子 931 MB） | 是，且要批准 |
| 12 | ADF / 双面 | `job.rs:149` 有 duplex；L3210 **无 ADF 无双面** | 只能靠 stub 离线验，真机不可测——验收项要写明这条边界 | 小 | 任务 #19 | 否 |
| 13 | 死链 + `/` 的入口 | `/` 是设备列表且链接全死（实测 `/ScannerCapabilities` 404、`/ScannerStatus` 404，而 `/eSCL/ScannerCapabilities` 200） | 见下面「13 的细节」——已实现 | 小 | — | 生效要 reload |
| 14 | 页面布局照 scanservjs 的三栏 | **已上盒**（`airsand-235006`，23:50）：左=设备+设置+三按钮，中=预览/区域等比框，右=上/左/宽/高 + 纸张圆片 | 剩的全是要动玻璃的：越界数字比成品尺寸、亮度/对比度（5）与批量（7）、滤镜（10）落位就在右栏与左栏空着的那两处 | 小 | — | 生效要 restart |
| 15 | 下拉框的外观（打开的那一层） | **已上盒**（同 `235006`）：`appearance: base-select` 把弹层搬进页面，弹层是四周留白的卡片、选中行是灰色药丸加主色的勾；`<option>` 的文案换成人话（JPEG/PDF、彩色/灰度/黑白、稿台玻璃/进纸器），`value=` 仍是设备原词 | 无（真浏览器里看过一张截图，数值与 `option:checked` 的深浅若还要调是 CSS 一行） | 小 | 14 | 否 |

## 1 的细节（已上盒，验收记录见 `DEPLOY.md` 23:10:34 那段）

能用现成的就不手搓——首版手搓的 `Texts` 表已经删掉，换成两个 crate：

- `rust-i18n = "4"`（4.2.4，MIT）：字符串是数据，放 `crates/airsane-escl/locales/airsane.yml`，
  `_version: 2` 让 `en:` / `zh-CN:` 并排写在同一个键下。**编译期**读进二进制
  （`lib.rs` 里 `rust_i18n::i18n!("locales", fallback = "en")`），所以盒子上没有 locale
  目录要装，也不存在"没人拷文件所以答了另一种语言"这种失败。YAML 的解析依赖只在 build
  侧，armv7 产物没变大。
- `accept-language = "3"`（3.1.0，MIT，**零依赖**）：`parse_with_quality` 按客户端自己
  排的权重返回标签，RFC 4647 里"读表顺序"这半是它做的，把标签映到 `Lang` 那半是我们的。
  （`unic-langid-matches` 在 crates.io 上不存在，404；`fluent-templates` 太重且停更。）
- 两个都是纯 Rust、无 `build.rs`、无 C，交叉编译那条路一点没动。

我们的只剩"怎么选"：`i18n.rs` 的 `Lang{En,Zh}` + `t`/`say`/`negotiate`。三类字符串区别对待：

- 我们写的话（标签、按钮、失败句）——两张表。
- 设备发来的值（`Platen`、`image/jpeg`）——**透传**。翻了译，页面和它 POST 的工票就脱节了，
  这是扫描页唯一不能被翻译弄掉性质。测试里钉住：中文页仍出 `name="Resolution"`、
  `<option value="image/jpeg" selected>`。
- 后端的原话（open 失败里的 SANE reason）——透传，不是我们写的，说不出它什么意思。

没有 cookie 也没有 session：语言挂在 URL 上（`?lang=zh-CN`），表单自己的 `action` 把它带过
POST；两者都没有才回落 `Accept-Language`，`q=0` 当拒绝而不是偏好，`zh` 的任何变体（含
`zh-Hant-TW`）都落到简体。失败写进 journal 的那行就是页面给的那句，所以中文页留中文日志，
里面的设备名和后端原文照留——那才是拿去 grep 的东西。

缺译从外面看不出来（`rust-i18n` 静默回落英文，页面会半中半英），所以有键集测试：
`every_key_is_said_in_both_languages`（zh 与 en 相同、或 zh 全是 ASCII，都算洞；`ui.uuid`
在 `SHARED` 白名单里）和 `both_languages_take_the_same_slots`（`%{slot}` 两张表都得在）。
未填的槽位**留在输出里可见**，写错键名是页面上看得见的 bug，不是悄悄丢掉后端原因。

验收前的一处实测依据：`a_page_is_answered_in_the_language_the_client_asked_for` 断言
`ScannerCapabilities` 在 `Accept-Language: zh-CN` 与不带该头时**逐字节相同**——协议文档不是
页面，iOS 和 sane-airscan 按字面解析它。`airsane-escl` 149/149 通过，workspace 全绿。

## 13 的细节（死链已上线，切换器待部署）

死链的根因不是模板，是 `page.rs main_page` 用 `blueprint.base_path` 反推 root。
盒子上 cmdline 没有 `--base-path`（实测 `/usr/local/bin/airsand --listen-port=8090
--mdns-announce=true --local-scanners-only=true --icon=/etc/airsane/Gnome-scanner.png`），
`base` 为空 → root 成 `/` → 链接指向 `/ScannerCapabilities`；可设备挂在
`scanner.path()` = `/eSCL` 下。`server.rs` 建 `ScannerLinks` 时又只塞了型号名，没带
每台设备自己的 path。扫描页那侧用的正是 `scanner.path()`，所以 `/eSCL/` 的链接是活的
——同一个毛病只坏一半，说明错的是拼路径的方式，不是漏了一个链接。

原提案是「`/eSCL` 当调试页、扫描页搬到 `/`」，**这条否掉了**：`scanner.rs:374 set_uri`
里第 0 台是 `/eSCL`，第 1 台起是 `/<uuid>`，每台本来就有自己的页面地址，`adminurl`
也已经各自指对（实测发的是 `http://printer:8090/eSCL`）。把扫描页搬到 `/` 等于让第二台
的 adminurl 落到第一台身上——只对单设备成立。

定下来的做法（已写进代码）：

- 链接一律按每台设备自己的 `Scanner::path()` 生成，`ScannerLinks` 多带一个 `path`。
  以后真接第二台也不会再长出一批死链。
- `/` 做快捷入口：**恰好一台**时直接是那台的扫描页，**两台以上**时是选择列表，
  **零台**时仍是那句 `No scanners found`。
- 每台设备的扫描页留在它自己的路径上（`/eSCL/`、`/<uuid>/`），POST 也在那儿，
  `/eSCL/ScanJobs` 等协议端点一个都没动。
- `adminurl` 因此不用改，也就省掉一次为改 TXT 字段而做的 reload。
- 回归测试：`the_root_is_the_scanner_page_when_there_is_one_scanner`、
  `the_root_chooses_between_scanners_and_no_link_is_dead`（后者把列表页里每个 `href`
  挨个请求一遍，非 200 就失败）。

多设备怎么切换（同批改动，还没上盒子）：`/` 只在两台以上时当列表，可一台设备
自己的扫描页上原先只有 Capabilities/Status 两个链接，第二台挂在 `/<uuid>` 下——
没人会输 UUID，所以从 `/eSCL` 根本到不了第二台。做法是页头下面加一行
`Switch to:`，把别每台各列一个链接：

- 排除自己按 `path` 而不是 `device_name`。`Server::new` 只让 `stable_name()`
  （`:1`/`:2`）和 `uuid()` 不同，同型号两台的 `device_name()` 与 `make_and_model()`
  一模一样，按名字过滤会把兄弟和自己一起滤掉，切换器永远不出现——这是第一次提交
  写错、被 `a_two_scanner_page_links_its_sibling_and_back` 抓住的地方。
- 链接文字带 disambiguate：`links()` 里给重名的第 n 台补 ` (n)`，用的是 `announce()`
  给 mDNS 实例名相同的规则，所以页面上的名字和 Windows 添加列表里的名字对得上。
- 一台时这行不画（`{% if !others.is_empty() %}`），单设备的盒子看不到多余的话。
- 回归测试：`the_page_links_the_other_scanners_by_name`、
  `a_two_scanner_page_links_its_sibling_and_back`。

## 顺序

0. **马上**：13 路由对调（死链是现在就能看见的毛病，且改动小）—— 已上线
1. **第一批**（都不动作业模型，stub 可验）：1 ✅ → 2 ✅ → 3 ✅ → 4 ✅ —— 四条都已上盒（23:10:34），
   剩的只有要动玻璃的那两项
2. **第二批**（要先量真机）：5、6
3. **第三批**（结构性）：8 → 7 → 9 → 10
4. **最后**：11

i18n 排最前不是因为它难，是因为批量、缩略图、纸张按钮、OCR 各带几十个词；
管道先铺好，新字符串默认就得填两张表。**这条现在生效**：加一条 UI 文案 =
`locales/airsane.yml` 加一个键（en + zh-CN 两行）+ `i18n.rs` 的 `KEYS` 加一行，
少写一边 `every_key_is_said_in_both_languages` 就红。

**2026-12-28 02:49:49 之后这张表的性质变了**：scanservjs 已 `stop` + `disable`（#68 第 3 步，
停前停后的数字在 `DEPLOY.md`「scanservjs 停掉并取消自启」那节）。所以表里这些行不再是
"顶掉 scanservjs 的前置"——Vue 页已经在线上一个人干活，缺什么都是页面自己的事。
它们剩下的意义只有 #61：内置那页（`/eSCL` 上 17,529 B、英文标签、无滤镜控件）要追到同等，
还是退成只给跑不了 JS 的客户端兜底。这条要单独定，不要顺手当成已经在做的事。

## 前端已定（2026-12-26 深夜推翻）：扒 scanservjs 的 Vue 源码，不手搓

**先记推翻的理由**：手搓那页到 2026-12-26 夜里已经有 15 条"照 scanservjs 换皮"的任务（#32、
#50–#53、#60、#63–#64…），每一条都是我在猜它长什么样，而它就在盒子上跑着。用户的话是
"我早让你扒前端，省得自己手搓，搞了半天还是不理想"——这条判断是对的，代价是我把"不接构建链"
当成了原则，而它其实只是一次没试。

下面这份是当时（同一晚、决定之前）核对的事实，仍然有效，只有结论换了：

2026-12-26 核对过盒子上装的 scanservjs 3.3.0（`/usr/lib/scanservjs`，node 在 :8080，nginx :8081 在前面）：
`client/` 只有 Vite 编译产物（`index.html` + `assets/index-WW9n6Drd.js` 806,761 B + 一个 CSS，
1.2 MB，压缩过、哈希名、**没有源码**），`server/` 是 148 KB Express。前端确实分离，
但它要的那套 API 不是"补齐后端"就完事：

- `/api/v1/context` 返的是 **scanimage 的选项模型**（`device.features['-y'].limits` 的
  min/max/step/multi）——我们这边是 SANE 描述符，形状不同，得为它单独造一层。
  → 已造，`crates/airsane-escl/src/api.rs`，并且是**逐键对实测输出**验的，不是对它的解析器验的。
- `files` 那一整组假设有磁盘 spool（output/thumbnail/preview 三个目录），缩略图和三档质量
  是 shell 出去调 ImageMagick（`api.js:138`、`config.js:133-165`）。
  → **#67 已做完主体（2026-12-27）**：spool 在 `crates/airsane-escl/src/spool.rs`，`.part` + rename
  保证半张扫描既不在磁盘列表也不在路由里出现；留存 512 MiB / 30 天，**每次写入前**扫一遍
  （`stage()` 顶部），没有计时线程。缩略图已补（**#69，2026-12-27**）：`Raster` 在行流水线里
  tee 一份近邻采样（`with_thumb(256)`，未知高度时采样自己减半），扫描作业留一路 JPEG，
  `POST /api/v1/scan` 落文件时一并存进 `thumbnails/<同名>`，于是
  `files/{name}/thumbnail` 有图了——ImageMagick 依然不装，因为读回 JPEG 这条路根本不走。
  内置页那条 eSCL 流不 tee（没有文件可放，白占内存）。
  `preview` 则**永远 200**：没有真预览时发 `preview/default.jpg`（上游那张，装在 spool 的
  preview 目录里，原样发不重编码），文件不在才现编码一张按玻璃比例的灰场——页面在它上面跑
  1 Hz 轮询，非 2xx 一律变红框（上游同理，`api.js:99-118`）。
- `package.json` 写 `"license": "GPL-2.0"`。**2026-12-26 深夜验了**：`api.github.com` 从盒子可达
  （这边 Windows 直连 github.com 是 ECONNRESET，所以先前"验不了"其实是路由问题不是许可问题），
  `sbs20/scanservjs` 的 `license.spdx_id` = `GPL-2.0`，tag `v3.3.0` = commit `1fe80e0`。
  GPL-2.0-**only** → 当时的 `GPL-3.0-or-later` 没有通路，所以它的字节**不能链进 `airsand`**。
  **2026-12-27：本仓库改成 MIT**（所有者的决定，许可的事到此为止，后面不再提）。结论没变、
  部署也没变：`ui/` 的字节仍然只在磁盘上，理由现在是构建——交叉编译只有 `cargo` 一条命令，
  node 一步都不上盒子。

**源码有，且能复现**。`ui/` 是 tarball `https://api.github.com/repos/sbs20/scanservjs/tarball/v3.3.0`
（973,480 B，sha256 `eb46e298…acff1`）里的 `app-ui`，58 个文件 457,884 B，带它自己的 LICENSE；
`scripts/ui.sh` 在这边 `npm ci`（234 包，34 s）+ `vite build`（1.41 s）出 4 个文件 1,189,556 B，
**四个 sha256 和盒子上 scanservjs 正在服务的那四个一字节不差**（`88f4a345…f4bb`、`540527eb…70f6`、
`adebf739…29b1`、`2d3a2c62…d460`）。这一条是"能改"的证据，也是"这是上游的、不是我们写的"的证据。
**2026-12-27 起这条只剩一半**：页面改名 **AirScand**（20 个 locale 的 `application-name`、
`<title>`、manifest、About 页加 "Powered by scanservjs" 并保留 Sam Strachan 的署名），css 和
icon 一字未动，js/html 的哈希因此和上游不再相同——"能改"的证据现在改成了"改过"的证据。

所以结构定成：**页面归磁盘，接口归二进制**。`--client-dir=PATH` 指过去，`ui/dist` 装在
`/usr/local/share/airsane-ui`（版本目录 + 软链原子换，回滚只动链子）；二进制里一个 GPL-2.0 字节
都不放（`ui/UPSTREAM.md` 钉着这条）。构建链没有换掉任何东西：`cargo` + zig 那条交叉编译路径
完全没动，node 只在**这台 Windows 上一次性出静态文件**，盒子照常不参与编译。
#67 之后 `--client-dir` 不给也自己找这个路径，unit 里不加参数。**已验（2026-12-27）**：
`ExecStart` 仍然四个参数，`diagnostics` 三条全 Found（`/usr/local/bin/airsand`、
`/usr/local/share/airsane-ui`、`/var/lib/airsand/scans`）。unit 这边加的只有
`StateDirectory=airsand`/`Mode=0750`——它要写 spool 了，这是它唯一的写目录。

**该偷的照偷**这句作废了——现在不是偷数值，是整页搬进来再改皮（#68）。搬进来的代价就是上面那句：
它得留在磁盘上。真出现"非 JS 不可"的需求再单独议这句话也作废：`ui/src/components/Scan.vue`
里那个 cropper 就是 JS，19,075 B，我们不必自己写。

i18n 那条**换成了 Vue 侧的规则**：`ui/` 自带 21 个 locale JSON，含 `zh.json`（5,676 B）——
中文界面是上游写的，不是我翻的。我们自己的 `locales/airsane.yml` 继续服务内置页，直到 #68 停掉它。
2026-12-28 内置页删了，`airsane.yml` 剩下的是状态页的 5 个键和失败提示的 7 个键（见 `DEPLOY.md`
"#89：内置页砍掉"）；同一天状态页加了浅色/深色切换，又是 3 个键，现在 15 个。

## 14 的细节：三栏照截图，跨栏靠 `form=`，不靠 JS

截图（scanservjs 3.3.0 中文界面，2048×1189）定的分工是三栏：**左=要灯做什么**（设备、来源、
分辨率、模式、批量、滤镜、格式 + 底部三个按钮），**中=灯做出来的图**，**右=指向玻璃的哪一毫米**
（上/左/宽/高、纸张尺寸、亮度/对比度）。这个顺序不是审美，是扫描这件事本身的顺序，照抄。

- 区域四框搬到右栏后就不在 `<form>` 里了。**用 HTML5 的 `form="scan"` 属性**把四个 `<input
  type=number>` 和七张纸张圆片挂回左栏那个 `<form id="scan">`——这正是"脚本才做得到"的那件事
  其实标签里就写着。代价是老掉队的浏览器不支持（iOS Safari 5.5+ 都行），后果是那几个字段不
  提交、工票退回纸张默认，所以离线测试钉住了属性确实渲染出来（`the_page_is_a_form_that_posts_
  to_the_scanner_itself`）。**真点一次已经做完**（23:43，headless Edge 走 CDP 真鼠标事件点
  `A5 Portrait`）：落到 `/eSCL?lang=zh-CN`，四框回 `0.0 / 0.0 / 148.0 / 210.0`，中栏标签
  `148.0 × 210.0 mm`，`#note` 空、灯没动——跨栏字段确实跟着 POST。
- 三栏用 `grid-column` **点名**而不是靠文档顺序：DOM 顺序是 form → region → stage（窄屏堆出来
  正好是 设置 → 区域 → 图），而自动放置遇到"列已定、行未定"的项时，若它的列在游标左边就把它
  挤到下一行——第一次截图里预览整块掉到表单下面就是这个，所以三格都写死 `grid-row: 1`，窄屏
  再一起还原成 `auto`。
- 空预览不再是"还没有扫描到内容"一句话，而是**把当前 Window 按比例画出来**（`aspect-ratio` +
  毫米标签）：100×150 在页面上就是一条横带，人在按下去之前看得见形状。这是截图那块裁切框的
  零脚本版本；真拖框仍然留给以后那 200 行。
- 第三个按钮 `清除预览`（`name=clear`）和 `paper` 走同一条分支：只回页面、不开作业，
  `jobs.state` 仍 `Idle`（`a_clear_button_takes_the_picture_and_scans_nothing`）。它不停东西——
  停是 `cancel` 那句话。
- 验证办法记一下，免得下次以为"UI 改动只能等人看"：临时加一条测试把 `scanner_page` 渲染到
  临时目录，`msedge --headless=new --window-size=… --screenshot=…` 截 `file:///`，1280/2000/520
  三种宽度各看一张，看完删测试。截图里那处 `epsonscan2:…` 换行、按钮在 1280 折行都是这样发现的。
- 右栏空着的位置就是 5（亮度/对比度）该来的地方；左栏"批量扫描""滤镜"两格是 7 和 10 的；
  顶栏 `文件`/`设置`/`关于` 三项等 12 的 spool 落地再给，不给假链接。

## 15 的细节：弹层进页面要开在 `::picker(select)` 上

"下拉框难看"差的是**打开的那一层**，不是收起时那行字。原生 `<select>` 的弹层由浏览器画在文档
之外，`option { padding }` 和选中色它一概不理——Windows 上就是那条蓝底。零脚本的解法是
`appearance: base-select`（Chromium 133+，本机 Edge 159），它把弹层搬进页面，于是 option 的整个
盒模型都归 CSS 了。

- **开关写在 picker 上，不是写在 select 上。** 只写 `.field select { appearance: base-select }`
  时，`getComputedStyle(select, '::picker(select)').appearance` 仍是 `none`，浏览器照旧画原生弹层：
  宽度按内容、四周不留白、没有勾，而 `option` 的颜色却生效——看上去就是"CSS 改了半天没反应"。
  补上 `select::picker(select) { appearance: base-select }` 之后 `appearance` 变 `base-select`，
  弹层才按 18px 内缩 + 8px 圆角画。这条是测出来的：同一个 headless Edge，线上页报 `none`、
  临时 probe 页报 `base-select`。
- 数值抄 scanservjs 自己的包（`/usr/lib/scanservjs/client/assets/index-CYvHSrdl.css`，366,704 B）：
  行 `font-size: 1rem` / `line-height: 1.5` / `letter-spacing: .03125em`，两种状态是叠在 surface
  上的半透明而不是主色填充（`--v-hover-opacity: .08`、activated `.12`）。**不嵌 Roboto**：那个包里
  `@font-face` 有 0 条，字体栈是 `Segoe UI,Roboto,…`，Windows 上两边都落 Segoe UI，嵌了反而只加体积。
- 勾留着（`option::checkmark` 只改颜色不改 `content`）：这是平台弹层唯一做对的东西，人靠它认
  "现在选的是哪个"。
- 选项文案换人话，`value=` 不动：`page.rs::value_text()` 把 `image/jpeg`→JPEG、`RGB24`→彩色、
  `Grayscale8`→灰度、`Platen`→稿台玻璃；设备报了个我们没词的值（`CMYK`、`RearTray`、
  `image/tiff`）就原样显示。`Choice` 早就把"发出去的值"和"看得懂的标签"分成两个字段，所以这条
  没碰工票——测试 `a_device_value_is_said_in_words_but_sent_in_its_own` 与
  `an_unlisted_device_value_stays_the_devices` 钉住。
- 截图办法补一条：`--headless=new` + CDP 真鼠标事件能打开弹层，但**弹层没进页面时
  `Page.captureScreenshot` 拍到的是原生那一层，改 CSS 拍出来逐字节相同**（我拿四个变体对比时
  就是被这个骗了一段）。判据不是图，是 `getComputedStyle` 里那个 `appearance`。
- 键表 43 → **48**，`airsane-escl` **157/157**。

## 2/3/4 的细节（已上盒，验收记录见 `DEPLOY.md` 23:10:34 那段）

区域这条线原本只有一个 `PaperSize` select，工票里 `XOffset/YOffset` 写死 0
（`form.rs ticket`），所以页面永远从纸张左上角扫整张纸。**定下来的模型是：四个数字框是唯一
真相，纸张名只是把值写进框里的手段**——第 3 条原话（"按钮把 A4/LTR/A3 回填到 #2 的四个框"）
就是这个意思，实现时照着做，别退回下拉框。

为什么不是"下拉框 + 四个框"并存：那样一改下拉框而框里还是旧值，服务端无从知道哪个是人最后
碰过的，扫出来是静默的错尺寸。拆成两种控件就分得开——`<input type=submit name=paper value="A4
Portrait">` 浏览器只发被按下的那颗，`form.has("paper")` 为真即"刚选的是纸张"，四个框按该纸张
重写；没有 `paper` 字段就按框里的数扫。`paper_window` 先读 `paper` 再读 `PaperSize`，所以手工
POST 的老 body 不破。

- 单位是**毫米**，`form::Window` 是这层唯一的换算处：`MM = 25.4/300`，`px300()` 出工票要的
  300dpi 点数，页面回显同一个 `Window`——框里的数就是后端拿到的数。`job.rs` 那边
  `geometry_writes` 早就吃 `Wanted.area`（M3.2 做的），守护进程一行没改。
- 越界**先保边距、再削宽高**。不用 `f64::clamp`：它在 low > high 时 panic，而设备描述符没给
  几何信息时正好会得出这种区间——"不许 crash"这条规矩在表单里的落点就是 `between()`，测试
  `the_area_boxes_hold_the_window_that_will_be_scanned` 末段钉住（`Left=900` → 边距削到玻璃减
  1mm，宽度只剩 1.0）。
- 质量三档 90/75/50 抄 scanservjs `config.js` 的 `convert -quality 92/75/50`，最高档取 90 而不是
  92，因为 90 是上游 AirSane `setQualityPercent(90)` 的数——没选时逐字节和换掉之前一样。
  `<x:Quality>` **不是 eSCL 元素**，是我们自己的：标准里只有格式没有压缩率。选"没选就不写这个
  元素"，好让 `Settings::ignored` 继续只列设备真被交代过又丢掉的东西。
- PNG 不受质量影响（无损），`airsane-encode/src/png.rs:96` 的 `Compression::Fast` 没动；PDF 里
  那张 JPEG 走同一个数。**别给 dpi 加 `max(1)`**：`jpeg.rs:53` 的 `if dpi > 0` 就是"不知道就不写
  密度"，写成 1 dpi 是倒退。
- `Choice` 多了 `text` 字段：设备发来的值 text==value（`image/jpeg` 照旧透传），我们自己写的档位
  text 走两张表；`name=` 属性永远是英文字段名，`!contains("name=\"分辨率\"")` 钉着。
- CSS 里 `.field::after` 画的是 select 的下拉三角，数字框要 `.field.num::after { content: none }`
  关掉，否则每个数字后面挂一个 ▾。

`airsane-escl` 156/156 通过（新增 6 条：`the_area_boxes_hold_the_window_that_will_be_scanned`、
`a_pressed_paper_overrules_the_boxes_it_refills`、`a_quality_tier_is_a_number_the_ticket_carries`、
`a_quality_asked_for_is_used_rather_than_ignored`、`a_paper_button_fills_the_area_and_scans_nothing`、
`a_clear_button_takes_the_picture_and_scans_nothing`），
workspace 全绿；键表 36 → 45，14 换上三栏后清掉三条没人再说的（`ui.backend`、`ui.documents`
被设备行取代，`ui.nothing` 被按比例画的空框取代）→ **43**。

## 三条不变的边界

- eSCL 的 XML 一律英文，那是协议不是页面。
- SANE 选项自己的标题（`Gamma`、`Threshold`）来自后端，只能透传；失败提示里
  嵌的后端原因（如 `SANE error 9 (Error during device I/O)`）只翻外壳、原文照留。
- ~~**内置页**零脚本，这条只约束 `page.rs`/`templates/`~~ —— 2026-12-28 随内置页一起作废：
  `page.rs`、`templates/`、`assets/scan.css` 都不在仓库里了，`/` 和每台设备的 path 上只有一张
  状态页（`status.rs`，无脚本无样式表外的请求）。页面那侧的规则由 `ui/` 自己带。
- 数值的来源必须是**量**，不是它的解析器。`/api/v1/context` 的验收是对盒子现装 3.3.0 的
  实测输出逐键比，不是照 `app-server/src/classes/feature.js` 的代码抄——正是这么比才抓到
  `model_of` 只带 `resolution` 和 SANE 定点数 215.899658 floor 成 215.8 这两个 bug。

## 新平台目标：macOS 主机支持（纳入排期）

这里的“macOS 支持”指在 Mac 上运行 `airsand` 服务端；Mac/iOS 客户端通过 eSCL 找到网络扫描仪
不等于服务端已经能在 macOS 上运行。现有 mDNS `Publisher` trait 和 `airsane-mdns` 中的注释已留出
Apple DNS-SD 的实现位置，但当前发布器走 Avahi，不能据此算作 macOS 支持。

按以下顺序逐项实施，不预先增加 C 依赖：

1. **构建基线**：加 macOS CI 原生跑 workspace 的 stub 测试，先列出编译/测试阻塞；把 CI 编译通过与
   “能驱动真实 SANE”分开验收。
2. **平台边界**：梳理并隔离 `cfg(unix)` 下的 Linux 专属实现（`netlink`、uevent、`/sys`/`/proc`、
   信号 ABI），保留 macOS 可用的 Unix 子进程代理；不让 Linux 事件代码在 macOS 上误报成功。
3. **SANE 运行时**：在 Homebrew/MacPorts 安装环境验证 dylib 的真实位置、后端配置和权限；用
   `--list`、`--dump-options`、`--test-scan` 验证枚举到扫描链路，并确认 SANE 仍只在子进程里。
4. **发现与变化通知**：为 `Publisher` 加 Apple DNS-SD 实现（TXT、冲突改名、撤销/重注册），Avahi
   留给 Linux；再按 C++ 参考中的 SystemConfiguration 网络通知和 libusb/IOKit 设备通知设计 macOS
   watcher，事件只触发重探测，不在 LAN 服务进程里打开 SANE。
5. **服务安装**：提供 `launchd` 配置及安装/卸载说明，明确 SANE 配置、运行用户、日志和 spool 路径；
   不改 Linux 的 systemd 与 Debian 打包。
6. **真机验收**：macOS 原生构建/测试通过后，在真实 Mac + SANE 扫描仪上验发现、扫描、取消、拔插后恢复，
   并从至少一个 eSCL 客户端验证 Bonjour 发现与扫描。

收口标准：第 1 阶段 CI 可重复；第 3–6 阶段按真机证据逐项通过，且设备掉线不结束服务进程。版本时间
待构建基线和真实设备验证后再定。
