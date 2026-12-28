# MiConnectLite-rm · Windows 多设备版

在 Windows 上与小米手机或平板互传文件、同步剪贴板、接收手机通知。多台设备可以同时连接，发文件时选接收端，通知按设备和应用分别设置。手机使用系统自带的「小米互传」，无需另装应用。

**[下载安装包 EXE](https://github.com/rmmmhhh/mi-connect-lite-rm/releases/download/0.2.5/MiConnectLite-0.2.5-windows-x86_64-setup.exe)**　·　[下载便携版 ZIP](https://github.com/rmmmhhh/mi-connect-lite-rm/releases/download/0.2.5/MiConnectLite-0.2.5-windows-x86_64.zip)　·　[更新说明与 SHA-256 校验文件](https://github.com/rmmmhhh/mi-connect-lite-rm/releases/tag/0.2.5)

**0.2.5 基于原作者 [CakeAL 的 MiConnectLite v0.3.0](https://github.com/CakeAL/mi-connect-lite/releases/tag/v0.3.0) 更新修改。** 修复 Windows 11 右键发送无响应、窗口顶部白条和设置页文字越界，改善切页、快传和通知动画。[查看完整更新说明](CHANGELOG-Windows-0.2.5.md)

适用于 **Windows 11 x64** 和 **Windows 10 22H2 x64**。当前版本为 0.2.5 正式版，安装包和主程序均未签名。

> [!WARNING]
> **Windows 10 模拟器下投屏有问题。** 在 Windows 10 22H2 虚拟机中，Redmi K20 Pro 允许投屏后，电脑收到了 1080 × 2340 的投屏配置，但没有显示手机画面。实体 Windows 10 电脑上的投屏效果尚未验证。

## 第一次使用

1. **安装并打开。** 先从系统托盘退出旧版。下载 EXE，保留「添加经典右键菜单」，点击「安装并运行」。以后双击桌面的 `MiConnectLite.exe` 就能启动，点击任务栏右下角的橙色图标打开面板。
2. **连接手机。** 默认仅同账号设备可发现电脑。跨账号或未登录互传时，请在可信网络打开「设置 → 设备与隐私 → 允许所有人发现」。 电脑和手机接入同一局域网，手机亮屏并开启「小米互传」。在电脑的「互传」页点「刷新」，找到手机名称。
3. **连接多台设备。** 在「账号」页扫码登录手机使用的小米账号。回到「互传」页，确认目标设备旁显示「同账号」，再按需开启通知同步。

安装版只在桌面放一个 EXE 启动器。主程序和运行库位于 `%LOCALAPPDATA%\Programs\MiConnectLite`。换电脑时请分享上面的**安装包**。便携版需完整解压 ZIP，再运行其中的 `MiConnectLite.exe`。

## 配置文件接收

手机能发现电脑，但发送一直等待时，请先确认两台设备在同一局域网，并按以下步骤配置接收权限。

- 首次安装时勾选「配置局域网文件接收」，通过 Windows 管理员确认后，选手机所在的可信 Wi-Fi 或以太网，点击「允许接收」。
- 已安装用户可以重新打开新安装包，点「修复或撤销接收设置」，无需退出、重装或重新登录。新版安装版和便携版均可直接在主程序「设置 → 接收目录 → 配置接收防火墙」中配置或撤销。
- 换网卡、网段或网络类别后可重新配置。请在移走或删除主程序前，使用「撤销本工具的设置」。不要在公共热点上允许接收。
- 工具仅为所选程序、网卡、网络类别和 IPv4 网段添加入站规则。相同条件的其他网络也可能匹配。企业策略或自定义阻止规则请交由管理员处理。

## 常用功能

| 想做什么 | 操作方法 |
| --- | --- |
| 右键发文件或文件夹 | Windows 10 直接右键，Windows 11 按 `Shift + F10`，选择「发送到手机（MiConnectLite）」。窗口在当前显示器中央打开。左侧核对文件，点击右侧的目标设备就会开始发送。 |
| 在手机和平板之间切换 | 在「互传」页点「下一台」或「切换设备」。常用设备可点「设为首选」。首选设备离线时快传会暂停，手动切换即可。 |
| 从手机发到电脑 | 在手机分享面板选择「小米互传」，点电脑名称。电脑端可在「互传」页查看传输记录、打开接收目录。 |
| 跨设备复制文字 | 在「剪贴板」页管理同步开关，默认开启。目前支持同账号设备间的短文本同步，单次最多 3072 字节。图片和长文本支持尚不完整。 |
| 批准手机发来的文件 | 在「通知 → 通知设置」开启「接收文件需电脑端批准」，在弹窗或「历史通知」中接受或拒绝。 |
| 只收指定应用的通知 | 打开「通知 → 通知设置 → 手机通知 → 设备与应用」，先选手机，再勾选应用并保存。每台手机可以用不同名单，首次同步需在手机端允许。 |
| 查看手机画面 | 在设备旁点「投屏」，根据手机提示确认。如果显示「正在等待投屏画面」，说明电脑已收到投屏配置，还没有收到视频帧。 |

无法识别为手机或平板的设备（例如 EMM）会显示电脑图标。发送前请核对设备名称。

## 界面预览

截图使用示例设备和账号，点击图片可查看原图。

### 右键发送

在资源管理器中右键选中文件，居中窗口会列出附近设备。左侧核对文件名，点击右侧的设备即可发送。

<p align="center">
  <a href="pic/windows-send-to.png"><img src="pic/windows-send-to.png" width="760" alt="右键发送窗口，左侧是旅行计划 PDF，右侧可选择电脑 EMM 或 Redmi K70 Pro"></a>
</p>

Windows 11 的右键与共享扩展为可选项。若原来的发送入口点了没反应，运行安装包并保留「修复旧版右键与共享扩展」勾选，用当前账号确认管理员权限。系统可能拒绝安装未签名的扩展。遇到这种情况，请使用经典右键菜单或「互传」页发送文件。

### 文件互传与剪贴板

| 切换设备与拖拽发送 | 跨设备剪贴板与同步记录 |
| :---: | :---: |
| [<img src="pic/windows-share.png" width="390" alt="互传页显示手机和平板，可切换首选设备或拖入文件">](pic/windows-share.png) | [<img src="pic/windows-clipboard.png" width="390" alt="剪贴板页显示两台已连接设备、双向同步开关和最近同步记录">](pic/windows-clipboard.png) |

### 手机通知

在「通知」里切换[历史通知](pic/windows-notifications.png)和「通知设置」。点「设备与应用」展开手机列表，点设备旁的「选应用」即可编辑名单。

| 选择要接收通知的设备 | 为每台设备勾选应用 |
| :---: | :---: |
| [<img src="pic/windows-notification-settings.png" width="390" alt="手机通知设置中只勾选手机，保留平板未选中">](pic/windows-notification-settings.png) | [<img src="pic/windows-notification-apps.png" width="390" alt="应用列表中已勾选短信、微信、飞书和美团外卖">](pic/windows-notification-apps.png) |

### 账号与设备连接状态

| 浅色模式 | 深色模式 |
| :---: | :---: |
| [<img src="pic/windows-account.png" width="390" alt="浅色账号页展示小米账号登录状态和两台同账号设备">](pic/windows-account.png) | [<img src="pic/windows-account-dark.png" width="390" alt="深色账号页展示手机和平板的同步连接状态">](pic/windows-account-dark.png) |

[安装、升级与移除](tools/windows/test-package/测试说明.txt) · [本地构建](tools/windows/test-package/README.md) · [Windows 客户端文档](apps/desktop-gpui/README.md)

本分支基于 [CakeAL/mi-connect-lite v0.3.0](https://github.com/CakeAL/mi-connect-lite/tree/v0.3.0) 修改，属于非官方项目，与小米公司无隶属、合作或授权关系。

---


## 上游项目介绍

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

[查看 Windows 多设备版界面预览](#界面预览)

## 上游版本与其他平台

如需 macOS 版或上游原版，请访问 [CakeAL/mi-connect-lite 的发布页](https://github.com/CakeAL/mi-connect-lite/releases/latest)。本分支的 Windows 多设备版请使用本文顶部的下载链接。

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

产物为 `C:\mcl-target\release\MiConnectLite.exe`。调试构建、无头测试与排错见 [Windows 壳 README](apps/desktop-gpui/README.md)，首次运行请参考[配置文件接收](#配置文件接收)。

**GitHub Actions**：

- [`.github/workflows/release.yml`](.github/workflows/release.yml) 在推送 `v*` 标签时构建并发布 macOS Apple Silicon、macOS Intel 和 Windows x86_64。它只做发布版本校验、三平台构建、产物校验与打包，以及不阻塞发布的 Windows 截图冒烟；Release 说明统一取自 [CHANGELOG.md](CHANGELOG.md) 中对应版本的章节（由 `taiki-e/create-gh-release-action` 解析）。手动 `workflow_dispatch` 只构建并上传工作流 artifact，不创建 Release。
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
