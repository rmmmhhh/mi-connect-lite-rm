# MiConnectLite-rm · Windows 多设备版

**MiConnectLite-rm 0.2.5 正式版基于原作者 [CakeAL 的 MiConnectLite v0.3.0](https://github.com/CakeAL/mi-connect-lite/releases/tag/v0.3.0) 更新修改。** 这是面向 Windows 的非官方多设备版，支持小米手机、平板与电脑互传文件、同步剪贴板、接收手机通知和投屏。手机端使用系统自带的「小米互传」，无需另装应用。

**[下载安装包 EXE](https://github.com/rmmmhhh/mi-connect-lite-rm/releases/download/0.2.5/MiConnectLite-0.2.5-windows-x86_64-setup.exe)**　·　[下载便携版 ZIP](https://github.com/rmmmhhh/mi-connect-lite-rm/releases/download/0.2.5/MiConnectLite-0.2.5-windows-x86_64.zip)　·　[更新说明与 SHA-256 校验文件](https://github.com/rmmmhhh/mi-connect-lite-rm/releases/tag/0.2.5)

适用于 **Windows 11 x64** 和 **Windows 10 22H2 x64**。升级前请从托盘退出旧版。安装包和主程序均未签名。

## 0.2.5 更新内容

- **右键发送**　修复 Windows 11 一级右键菜单和「共享」仍指向桌面旧目录，点击后没有弹出设备选择窗口的问题。安装器会识别当前用户已注册的旧扩展，默认勾选修复。
- **界面动画**　面板开合、导航切换、开关和滚动条可在动画中途平滑换向。减轻切页闪白，修复面板顶边露出白条的问题。关闭 Windows 动画效果后，重新打开面板即可跳过动画。
- **通知与快传**　快传浮窗和自绘通知淡入，传输进度条平滑更新。多条通知同时出现时，窗口高度会随卡片数量调整。
- **设置页**　长日志路径在中间省略，保留盘符和文件名。「打开日志文件」按钮保持完整，更新操作在空间不足时自动换行。

> [!WARNING]
> **Windows 10 模拟器下投屏仍有已知问题。** 此前在 Windows 10 22H2 虚拟机中，Redmi K20 Pro 允许投屏后，电脑仍未显示手机画面。本版尚未在实体 Windows 10 电脑上验证投屏。

[Windows 多设备版源码与使用说明](https://github.com/rmmmhhh/mi-connect-lite-rm/tree/0.2.5) · [配置文件接收](https://github.com/rmmmhhh/mi-connect-lite-rm/tree/0.2.5#配置文件接收) · [原作者 CakeAL 的项目](https://github.com/CakeAL/mi-connect-lite)

## 界面预览

| 历史通知 | 手机通知设置 |
| :---: | :---: |
| [<img src="https://raw.githubusercontent.com/rmmmhhh/mi-connect-lite-rm/0.2.5/pic/windows-notifications.png" width="390" alt="查看通知历史和接收文件记录">](https://github.com/rmmmhhh/mi-connect-lite-rm/blob/0.2.5/pic/windows-notifications.png) | [<img src="https://raw.githubusercontent.com/rmmmhhh/mi-connect-lite-rm/0.2.5/pic/windows-notification-settings.png" width="390" alt="在通知设置中按设备选择应用">](https://github.com/rmmmhhh/mi-connect-lite-rm/blob/0.2.5/pic/windows-notification-settings.png) |

![Windows 多设备版右键发送](https://raw.githubusercontent.com/rmmmhhh/mi-connect-lite-rm/0.2.5/pic/windows-send-to.png)

---

## 上游项目介绍


> 非官方项目，与小米公司无隶属、合作、授权或背书关系。相关产品名称与商标归各自权利人所有。

用 **Rust** 实现 HyperConnect / Lyra 跨平台互操作核心，macOS 客户端采用 **Rust + SwiftUI**，Windows 客户端采用 **Rust + GPUI**。**无需 Electron、不依赖官方「小米互联服务.app」，手机端也不用安装第三方伴侣 App**，直接与 HyperOS 的「小米互传」「妙享桌面」、跨设备剪贴板和通知能力互通。

![MiConnectLite 界面展示](pic/展示.jpg)

## 功能

**互传与账号**
- mDNS 自动发现与 BLE 辅助扫描；支持历史设备回退、手动地址和设备固定。
- 小米账号扫码登录、云端设备证书与同账号免确认互认；也可关闭账号模式，改由手机确认接收。
- 双向文件互传：手机 → 电脑自动接收；电脑 → 手机主动发送，支持多文件、文件夹、自定义接收目录和传输历史。
- 支持面板拖拽发送；macOS 另有***屏幕顶部全局拖拽发送框***，Windows 在面板隐藏时通过托盘快传小窗拖拽发送。

**剪贴板与通知**
- 跨设备剪贴板实时双向同步（当前为短文本，≤ 3072 字节）：自动重连、敏感内容过滤、防回环与同步日志。
- 手机锁屏通知同步，可***自定义订阅***应用名单；***短信验证码自动复制到电脑剪贴板***。
- 点击通知可直接打开对应应用的独立窗口。

**妙享桌面（投屏）**
- 主屏投屏与***独立应用窗口***；支持最近应用列表、应用接力、窗口置顶和投屏音量调节。
- 鼠标（***右键可以返回***） / 滚轮、***触控板多指手势***、键盘操作和底部导航键。
- 独立应用窗口支持拖边缩放与***平板模式显示***。

<details>
<summary>独立窗口平板模式</summary>

![MiConnectLite 独立窗口平板模式](pic/独立窗口平板模式.jpeg)

</details>

- ***跨端文件拖拽***：文件、图片可直接拖入主屏或独立窗口投放。
- 跨端生物识别解锁：macOS 支持 `MiTrustService` 跨端触控 ID 解锁，Windows 支持 Windows Hello 解锁。

**手机相机**
- 前置 / 后置镜头实时预览、切换、镜像、旋转与 16:9 / 9:16 裁切。
- macOS 支持***直推 OBS Virtual Camera***，两端均提供本地 HTTP MPEG-TS 流供 OBS 等软件拉取。

<details>
<summary>手机相机推流obs</summary>

![MiConnectLite 手机相机推流obs](pic/手机相机推流obs.jpeg)

</details>

**系统集成**
- macOS：原生菜单栏应用、Dock 图标与窗口管理、登录时启动，macOS 26 及以上提供 Liquid Glass 外观。
- Windows：Win32 托盘常驻、Rust + GPUI 的 Win11 Fluent 风格面板（浅 / 深主题、DPI 自适应）、登录时启动、WinRT Toast 与通知权限检测、托盘快传小窗、HEVC 解码器检测与 Microsoft Store 跳转。
- 两端均支持 GitHub Release 更新检查、运行日志、本机广播名称与后台服务启停。
- 提供纯 Rust 命令行 `mcl`，覆盖登录、证书、互传、剪贴板与投屏探测等能力。

**低资源占用**
- 两端都是原生实现，不运行 Electron：macOS 客户端使用 Rust + SwiftUI，Windows 客户端使用 Rust + GPUI（无 WebView、无 XAML）。

| 指标 | MiConnectLite（Windows 版） | MiConnectLite（macOS 版） | 小米互联服务.app（官方） |
| --- | ---: | ---: |
| 应用体积 | 约 23 MB（x86_64 Release） | 12.4 MB（Apple Silicon） | 617.2 MB |
| 常驻内存（未打开投屏） | 约 30 MB（进程工作集） | 约 22 MB |  约 600 MB |

> macOS 版对比官方「小米互联服务.app」（Apple Silicon 本机实测）：体积 **12.4 MB** 对 617.2 MB，空闲常驻内存 **约 22 MB** 对约 600 MB。体积按 `du -sk` 统计；MiConnectLite 的空闲内存指未打开投屏时 `top` / `vmmap --summary` 的物理内存占用。Windows 数据来自本机 x86_64 Release 构建；内存为未打开投屏时进程工作集（`WorkingSet64`），包含共享页面，会随连接、面板与投屏会话变化。官方内存为 Electron 多进程架构的典型量级，不是同条件采样。

<details>
<summary>Windows 11 界面截图</summary>

| 互传 | 设置 |
| --- | --- |
| <img src="pic/windows-share.png" alt="Windows 面板：互传页" width="280"> | <img src="pic/windows-settings.png" alt="Windows 面板：设置页" width="280"> |
| **剪贴板** | **账号** |
| <img src="pic/windows-clipboard.png" alt="Windows 面板：剪贴板页" width="280"> | <img src="pic/windows-account.png" alt="Windows 面板：账号页" width="280"> |

</details>

## 上游项目下载

**[下载原作者 CakeAL 的最新版本](https://github.com/CakeAL/mi-connect-lite/releases/latest)**

| 系统 | 架构 | Release 资产 |
| --- | --- | --- |
| macOS 14+ | Apple Silicon（arm64） | `MiConnectLite-<version>-macos-arm64.zip` |
| macOS 14+ | Intel（x86_64） | `MiConnectLite-<version>-macos-x86_64.zip` |
| Windows 11 | x86_64 | `MiConnectLite-<version>-windows-x86_64.zip` |

macOS 的 Apple Silicon 与 Intel 是两份独立构建，请按芯片选择。Release 同时提供 `SHA256SUMS.txt`，用于校验全部压缩包。

## 平台与构建

| 平台 | 客户端 | 要求 |
| --- | --- | --- |
| macOS 14+（Apple Silicon / Intel） | Rust + SwiftUI 原生菜单栏应用 | Liquid Glass 需 macOS 26+；Apple Silicon 发布构建使用 macOS 27 / Xcode 27，Intel 使用 macOS 26 / Xcode 26 |
| Windows 11（x86_64） | Rust + GPUI 原生托盘应用，位于 `apps/desktop-gpui` | 最新 stable Rust（MSVC 工具链）、CMake，Release 构建另需 NASM |
| 命令行 `mcl` | 与两个客户端共用 Rust 核心 | 最新 stable Rust，支持 `--locked` 构建 |

**macOS**

```sh
./scripts/build-macos-app.sh
open target/macos/MiConnectLite.app
```

首次启动请允许「本地网络」与「蓝牙」权限；接管三指手势还需辅助功能 / 输入监控权限。`--arch arm64|x86_64` 可指定架构，参数与交叉构建说明见 [AGENTS.md](AGENTS.md)。

**Windows 11**

```powershell
powershell -ExecutionPolicy Bypass -File apps\desktop-gpui\build.ps1 -Release
```

产物为 `C:\mcl-target\release\MiConnectLite.exe`。调试构建、无头测试与排错见 [Windows 壳 README](apps/desktop-gpui/README.md)，首次运行可参考 [防火墙放行脚本](tools/windows/setup-firewall.ps1)。

**GitHub Actions**：

- [`.github/workflows/release.yml`](.github/workflows/release.yml) 在推送 `v*` 标签时构建并发布 macOS Apple Silicon、macOS Intel 和 Windows x86_64 三份产物。它只做发布版本校验、三平台构建、产物校验与打包，以及不阻塞发布的 Windows 截图冒烟；Release 说明统一取自 [CHANGELOG.md](CHANGELOG.md) 中对应版本的章节（由 `taiki-e/create-gh-release-action` 解析）。手动 `workflow_dispatch` 只构建并上传工作流 artifact，不创建 Release。
- 格式化、Clippy、Rust / Swift / Windows 无头测试与结构门禁保留在本地 `gate.ps1` / `scripts/check-structure.sh`，不随每次推送或标签发布自动运行。

## 文档

- [更新日志（CHANGELOG）](CHANGELOG.md) — 每个版本的发布说明与下载链接
- [macOS 功能清单](docs/macos-features.md) — 功能、交互入口、底层模块与验证状态
- [Windows 客户端](docs/windows-port.md) — 功能、平台差异与依赖
- [Windows 壳 README](apps/desktop-gpui/README.md) — 架构、构建、测试与截图
- [跨平台职责](docs/cross-platform.md)
- [小米互传设备卡片：名称、图标与设备类型](docs/mishare-device-identity.md)
- [开发者 / Agent 指南](AGENTS.md)

## 已知限制

- 剪贴板同步目前只支持短文本（≤ 3072 字节）；超长文本与图片的按需拉取尚未完善。
- 使用 `MiConnectLite.app` 或 `mcl native-*` 前，请退出官方「小米互联服务.app」，避免竞争 mDNS 身份与端口。
- Windows 的 HEVC 投屏与手机相机依赖系统已安装的 Media Foundation HEVC 解码器（OEM HEVC 视频扩展或显卡 MFT）；缺少 HEVC 组件时，应用会在启动媒体功能时提示并可一键跳转 Microsoft Store。
- Windows 的 OBS 桥接只提供本地 HTTP MPEG-TS 拉流，不像 macOS 支持 OBS Virtual Camera 直推；Windows 无法在无驱动的情况下全局接管系统三指手势，且从浏览器或第三方文件管理器拖起文件不会自动弹出托盘快传小窗。完整差异见 [Windows 客户端](docs/windows-port.md)。

## License

[MIT](LICENSE)

---

## 免责声明与法律声明 / Disclaimer & Legal Notice

> [!IMPORTANT]
> 本项目基于 [MIT License](LICENSE) 开源。下载、构建、分发或使用本项目的源码及二进制产物，即表示您已阅读、理解并同意以下合规说明与免责条款。

### 1. 无官方关联与商标声明（Non-Affiliation & Trademarks）

- **mi-connect-lite / MiConnectLite** 为完全独立的第三方开源软件项目，与小米科技有限责任公司（Xiaomi Inc.）及其任何关联公司均无隶属、合作、授权、赞助或背书关系。
- 本仓库文档、界面或代码中提及的 “Xiaomi”、“小米”、“HyperOS / 澎湃互联”、“MIUI”、“小米互传”、“MiShare”、“妙享桌面”、“Lyra” 等产品名称与注册商标均为其各自权利人的合法财产，此处仅作**互操作兼容性说明**之用。
- 本仓库**不包含**任何厂商专有二进制文件、闭源动态库、官方应用资源、官方私钥或受版权保护的原始代码；全部实现均为面向跨平台协议互操作的独立原创 Rust / Swift 代码。

### 2. 使用目的与合规义务（Lawful & Personal Interoperability Use）

- 本项目旨在探索 macOS（及后续跨平台适配）与移动设备间的原生协议互操作技术，仅限用户在自己合法拥有或已获得明确授权的个人设备之间使用。
- 严禁将本项目用于未经授权访问他人设备、绕过设备安全限制、商业化冒充官方客户端、恶意自动化滥用，或任何违反您所在国家/地区法律法规及设备厂商服务条款的用途。

### 3. 账号认证与数据隐私（Account & Privacy Notice）

- **mi-connect-lite / MiConnectLite** 不设任何第三方云端中转服务器。扫码登录由用户主动发起并直接与官方 Passport / 云端接口通信，生成的本地密钥、证书与凭据存储在每用户配置目录的 `mcl` 下（Windows 为 `%APPDATA%\mcl\`，macOS / Unix 为 `~/.config/mcl/`，Unix 权限为 `0600`）；局域网传输（mDNS、UDP/KCP、TCP）及 BLE 辅助发现均在本地设备间直连完成。
- 使用第三方客户端登录账号或调用相关接口可能触发官方风控或违反部分服务条款，由此产生的一切账号限制、认证失效或兼容性问题由用户自行评估并承担责任。

### 4. 无担保与免责条款（No Warranty / Limitation of Liability）

- 本软件按“现状”（AS-IS）提供，不附带任何明示或默示的担保，包括但不限于适销性、特定用途适用性、持续可用性及不侵权担保。上游系统更新或协议变更可能导致部分或全部功能随时失效。
- 在适用法律允许的最大范围内，项目作者及贡献者不对因使用或无法使用本软件而产生的任何直接、间接、偶然、特殊或后果性损害（包括但不限于数据丢失、系统异常、网络中断或账号问题）承担任何责任。

### 5. 权利人通知（Takedown / Rights-Holder Contact）

- 如任何商标、著作权或相关权利人认为本仓库中的任何内容侵犯了您的合法权益，请通过 GitHub Issue 或仓库维护者公开联系方式与我们联系，我们将在核实后及时处理并移除相关内容。
