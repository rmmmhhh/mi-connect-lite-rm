# Changelog

MiConnectLite 的版本变更记录。格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循 [Semantic Versioning](https://semver.org/lang/zh-CN/)。

发布时，GitHub Actions 会从本文件中读取与 `v*` 标签对应版本的章节作为 GitHub Release 说明。

## [Unreleased]

## [0.2.5] - 2026-12-28

### MiConnectLite-rm · Windows 多设备版

- **右键发送**　修复 Windows 11 一级右键菜单和「共享」仍指向桌面旧目录，点击后没有弹出设备选择窗口的问题。安装器会识别当前用户已注册的旧扩展，默认勾选修复。
- **界面动画**　面板开合、导航切换、开关和滚动条可在动画中途平滑换向。减轻切页闪白，修复面板顶边露出白条的问题。关闭 Windows 动画效果后，重新打开面板即可跳过动画。
- **通知与快传**　快传浮窗和自绘通知淡入，传输进度条平滑更新。多条通知同时出现时，窗口高度会随卡片数量调整。
- **设置页**　长日志路径在中间省略，保留盘符和文件名。「打开日志文件」按钮保持完整，更新操作在空间不足时自动换行。

## [0.2.4] - 2026-12-27

### MiConnectLite-rm · Windows 多设备版

- 基于原作者 [CakeAL 的 MiConnectLite v0.3.0](https://github.com/CakeAL/mi-connect-lite/releases/tag/v0.3.0) 更新修改，整合通知中心、传输审批、多设备快传和投屏重连。
- 手机通知统一移至「通知 → 通知设置」，按手机保存应用名单。默认发现范围调整为同账号设备。
- 改进文件接收应答与重试，保留重复文件处理和 HEVC 软件解码。[完整说明与下载](CHANGELOG-Windows-0.2.4.md)

## [0.2.1-test.3] - 2026-12-22

### Windows 多设备测试版

- 修复手机向电脑互传文件时因 Windows 防火墙拦截导致发送一直等待、电脑收不到文件的问题。
- 安装包新增「配置局域网文件接收」和「修复或撤销接收设置」。安装版和便携版也可从「设置 → 接收目录 → 配置接收防火墙」选择可信网络，确认后允许接收。
- Windows 10 22H2 虚拟机仍可能在手机允许投屏后没有画面，实体 Windows 10 电脑上的投屏尚未验证。

## [0.2.1] - 2026-12-17

### Fixed

- **Windows 登录与自启**：账号凭据、设备证书、匿名设备密钥与 CLI 配置改为固定在 `%APPDATA%\mcl`（macOS / Unix 仍为 `~/.config/mcl`），不再依赖进程的当前工作目录；修复从登录自启运行时出现 `create .\.config\mcl: 拒绝访问 (os error 5)`、无法保存账号的问题。旧版 `.config\mcl` 中的 `account.json`、`identity.json`、`device.key` 会在首次启动时自动迁移，无需重新扫码登录；迁移只执行一次，退出登录后不会重新导入旧凭据。
- **Windows 剪贴板**：修复连接成功后的重连竞态、手动断开后重新开启开关不恢复自动连接、短信验证码双写，以及休眠 / 唤醒后旧 Mesh 未及时重建的问题；剪贴板被其他程序短暂占用时会重试读取，并完善敏感内容识别与防回环。
- **相机与媒体**：修复相机握手阻塞新窗口、关闭窗口后旧握手仍占用连接的问题；macOS 启动相机前先让出同账号通知 Mesh 并刷新过期端口；Windows 在相机 / 投屏切换时正确唤醒 Mesh、避免定时探测干扰媒体主连接。
- **同账号 Mesh 与连接恢复**：修复投屏、相机、文件传输的临时连接退出时误清健康的剪贴板 Mesh，修复逻辑断连误匹配、离线重注册间隔、KCP 重传退避上限与入站临时端口覆盖手机监听端口等问题，提升断线重连与剪贴板恢复稳定性。
- **设备发现**：修复 mDNS 轮询每包阻塞 500ms 以及逐包休眠导致旧端口刷新缓慢的问题，让重启或切换网络后的手机更快恢复连接。
- **macOS 与 mc-ffi**：修复投屏进程退出卡死并增加超时兜底；修复剪贴板连接成功回调重入加锁导致的界面死锁。
- **发布流程**：发布说明合并到根目录的 `CHANGELOG.md`，Release 工作流使用 `taiki-e/create-gh-release-action` 按版本标签读取对应章节创建 Release，再上传校验后的三平台产物。

### 下载

- macOS 14+（Apple Silicon，arm64）：[MiConnectLite-0.2.1-macos-arm64.zip](https://github.com/CakeAL/mi-connect-lite/releases/download/v0.2.1/MiConnectLite-0.2.1-macos-arm64.zip)
- macOS 14+（Intel，x86_64）：[MiConnectLite-0.2.1-macos-x86_64.zip](https://github.com/CakeAL/mi-connect-lite/releases/download/v0.2.1/MiConnectLite-0.2.1-macos-x86_64.zip)
- Windows 11（x86_64）：[MiConnectLite-0.2.1-windows-x86_64.zip](https://github.com/CakeAL/mi-connect-lite/releases/download/v0.2.1/MiConnectLite-0.2.1-windows-x86_64.zip)
- 校验文件：[SHA256SUMS.txt](https://github.com/CakeAL/mi-connect-lite/releases/download/v0.2.1/SHA256SUMS.txt)

macOS 的 Apple Silicon 与 Intel 是两份独立构建，请按芯片选择。功能与平台差异详见 [README](https://github.com/CakeAL/mi-connect-lite/blob/v0.2.1/README.md)。

### 已知限制

- 剪贴板同步目前只支持短文本（≤ 3072 字节），超长文本与图片的按需拉取尚未完善。
- macOS 使用前请退出官方「小米互联服务.app」，避免竞争 mDNS 身份与端口。
- Windows 的 HEVC 投屏与手机相机依赖系统已安装的 Media Foundation HEVC 解码器；缺少时需通过提示安装 OEM HEVC 视频扩展。
- Windows 的 OBS 桥接只提供本地 HTTP MPEG-TS 拉流，不支持 macOS 的 OBS Virtual Camera 直推；Windows 也无法在无驱动的情况下全局接管系统三指手势。

## [0.2.0] - 2026-12-17

> 2026-12-17 重新发布：替换此前发布的 0.2.0 资产，修复 Windows 手机相机连接问题。

相较 v0.1.0，v0.2.0 新增了完整的 **Windows 11 客户端**，并补齐了 macOS 客户端在锁屏通知、手机相机、独立应用窗口、投屏音频与跨端拖拽等方面的能力。

### 新增 Windows 11 客户端（Rust + GPUI）

- 全新的纯 Rust **GPUI** 托盘应用：Win11 Fluent 风格自绘面板、浅 / 深主题、DPI 自适应、托盘常驻和面板动效；不使用 Electron、WebView 或 XAML，分发为单个 `MiConnectLite.exe`。
- 进程内驱动共享协议栈：WinRT BLE `FC66` 辅助发现、历史设备缓存与并发单播回退、设备固定和手动 `IP:端口` 直连；嵌入扫码登录、云端设备证书签发与同账号免确认互认。
- 双向文件互传：手机 → Windows 自动接收，Windows → 手机支持多文件和文件夹递归发送；支持面板拖拽、托盘快传小窗、自定义接收目录、传输记录及资源管理器 `/select` 定位。
- 跨设备剪贴板：实时双向同步、自动重连与指数退避、手动连接/断开、与投屏互斥、敏感内容过滤、防回环及最近 50 条同步日志预览。
- 手机锁屏通知：WinRT Toast 展示、Windows 通知权限检测、点击通知直接打开对应应用窗口、自定义订阅名单、运行中重新加载名单，以及短信验证码自动复制到本机剪贴板。
- 妙享桌面：主屏投屏、独立应用窗口、最近应用列表与手输包名、应用接力、四档显示密度、跨端文件拖拽、Windows Hello 跨端解锁。
- 投屏交互与音画：Media Foundation H.264 / HEVC 解码、AAC-LC / S16LE PCM 音频播放与本机音量调节；支持鼠标 / 右键返回 / 滚轮、键盘与 IME 输入、粘贴、触控板连续滚动和双指捏合，底部 dock 提供导航、音量、显示密度与置顶。
- 投屏性能：主路径使用 D3D11 VideoProcessor 将 NV12 画面直出到穿透覆盖窗口，无需 CPU 回读与 GPUI 上传；媒体结束后释放 GPU 缓存，空闲时回收工作集。缺失 HEVC 解码器时自动检测并提供 Microsoft Store 一键安装入口。
- 手机相机：前后镜头切换、镜像、旋转、16:9 / 9:16 裁切、窗口置顶，以及供 OBS 等软件拉取的本地 HTTP MPEG-TS 流；修复通知同步后手机不响应相机请求、连接与错误状态提示不可见，以及关闭后立即重开失败的问题。
- 系统集成：登录时自动启动、界面内编辑广播名称、界面内手动直连地址、GitHub Release 更新检查、2 MiB 轮转日志与资源管理器定位。

### macOS 客户端新增与增强

- **锁屏通知同步**：同步手机锁屏通知，内置常用应用订阅名单并支持自定义 JSON 名单与热重载；短信验证码自动复制到剪贴板；点击通知直接打开对应应用的独立窗口。
- **手机相机**：原生实时预览、前后镜头切换、镜像、画面裁切与旋转；支持 OBS Virtual Camera 直推和本地回环 HTTP MPEG-TS 流。
- **独立应用窗口**：从手机最近应用列表或手动输入包名打开应用，支持拖边缩放、四档 16px 对齐显示密度与平板模式；新增应用接力。
- **妙享桌面音频**：支持 AAC-LC / S16LE PCM 投屏音频播放与本机音量调节。
- **触控板与手势**：新增双指滑动、捏合缩放 / 旋转、三指上滑多任务 / 下滑回桌面，以及全局三指手势接管。
- **跨端文件拖拽**：文件 / 图片拖入主屏或独立应用窗口投放，也支持从手机拖出文件落到 Mac。
- **互传增强**：文件夹递归发送、设备固定、手动地址直连、历史设备缓存与并发单播回退、默认接收目录 `~/MiConnect`（避免后台写入 `~/Downloads` 的 TCC 提示）。
- **剪贴板增强**：连接失败退避重试、投屏期间自动暂停并在媒体窗口关闭后恢复，以及同步日志中的发送与接收内容摘要。
- **窗口与系统集成**：独立应用 / 投屏 / 手机相机窗口支持 Dock 图标、最小化、关闭与 Dock 菜单重新打开。

### 两端共用核心与其他新增

- 抽取并补充跨平台 Rust 业务核心 `mc-core`（设备合并与缓存、剪贴板连接策略、通知订阅与验证码提取、投屏视口策略、相机裁切状态）。
- 新增共享的通知同步、投屏输入映射与音频、手机相机取流、独立应用子屏、跨端拖拽协议及设备身份统一实现。
- GitHub Actions 新增 Windows x86_64 构建，与 macOS Apple Silicon（arm64）和 macOS Intel（x86_64）一起发布；Release 提供 `SHA256SUMS.txt`。
- 新增 Windows 无头界面测试、Rust 共享规则单元测试和本地真实 Socket 双向集成测试，发布前统一运行 fmt / clippy / test 门禁。

### 下载

- macOS 14+（Apple Silicon，arm64）：[MiConnectLite-0.2.0-macos-arm64.zip](https://github.com/CakeAL/mi-connect-lite/releases/download/v0.2.0/MiConnectLite-0.2.0-macos-arm64.zip)
- macOS 14+（Intel，x86_64）：[MiConnectLite-0.2.0-macos-x86_64.zip](https://github.com/CakeAL/mi-connect-lite/releases/download/v0.2.0/MiConnectLite-0.2.0-macos-x86_64.zip)
- Windows 11（x86_64）：[MiConnectLite-0.2.0-windows-x86_64.zip](https://github.com/CakeAL/mi-connect-lite/releases/download/v0.2.0/MiConnectLite-0.2.0-windows-x86_64.zip)
- 校验文件：[SHA256SUMS.txt](https://github.com/CakeAL/mi-connect-lite/releases/download/v0.2.0/SHA256SUMS.txt)

macOS 的 Apple Silicon 与 Intel 是两份独立构建，请按芯片选择。功能与平台差异详见 [README](https://github.com/CakeAL/mi-connect-lite/blob/v0.2.0/README.md)。

### 已知限制

- 剪贴板同步目前只支持短文本（≤ 3072 字节），超长文本与图片的按需拉取尚未完善。
- macOS 使用前请退出官方「小米互联服务.app」，避免竞争 mDNS 身份与端口。
- Windows 的 HEVC 投屏与手机相机依赖系统已安装的 Media Foundation HEVC 解码器；缺少时需通过提示安装 OEM HEVC 视频扩展。
- Windows 的 OBS 桥接只提供本地 HTTP MPEG-TS 拉流，不支持 macOS 的 OBS Virtual Camera 直推；Windows 也无法在无驱动的情况下全局接管系统三指手势。
