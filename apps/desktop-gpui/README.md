# MiConnectLite 桌面壳（GPUI，Windows）

纯 Rust 的 Windows 11 托盘应用，界面基于上游 `gpui 0.3` / `gpui_platform 0.3`。它在进程内直接驱动 `crates/*` 的共享协议栈：接收服务、扫码登录、剪贴板/通知、投屏与相机都在同一进程内运行，没有 WebView、XAML、子进程或命令行窗口。功能清单与平台差异见 [Windows 客户端文档](../../docs/windows-port.md)。

## 与 macOS 版的对应关系

| macOS（SwiftUI + `mc-ffi`） | Windows（GPUI 壳） |
| --- | --- |
| 菜单栏图标、弹出面板、Dock 窗口管理 | Win32 托盘图标、右下角悬浮面板、独立投屏/相机窗口 |
| `NSPasteboard` 剪贴板与系统通知 | `clipboard-win` 剪贴板后端与 WinRT Toast |
| VideoToolbox / Core Audio | Media Foundation 解码；主投屏经 D3D11 VideoProcessor 直出穿透覆盖窗口，音频经 `waveOut` 播放 |
| CoreBluetooth | WinRT `BluetoothLEAdvertisementWatcher` 解析 `FC66` 广播；解析规则来自共享 `mc-ble` |
| launchd 自启 | 设置页写 `HKCU\...\Run\MiConnectLite`（与 `mcl install` 同一值） |
| Touch ID 跨端解锁 / OBS 直推 | Windows Hello（CNG RSA-2048 + `UserConsentVerifier`）/ 本地 HTTP MPEG-TS 流 |

## 资源管理器发送

右键发送和共享入口使用独立窗口，在鼠标所在显示器的工作区居中。左侧显示所选文件，右侧点击设备后才发送。主面板的待发列表单独保留。窗口上限为 840 × 500 DIP，自动适应较小的工作区。

设备图标根据设备名称或手动填写的型号显示。识别不到手机或平板型号的设备（如 EMM）使用电脑图标。图标只影响显示，不参与协议和权限判断。

## 代码入口

- `src/main.rs`：单实例互斥、`AppUserModelID`、托盘常驻；隐藏的 `RootView` 面板与快传小窗在这里创建。支持 `--screenshot <dir>` 离屏截图模式。
- `src/app.rs`：`RootView` 状态、分页（互传 / 剪贴板 / 通知 / 账号 / 设置）、服务事件轮询、通知/验证码展示与空闲工作集回收。
- `src/service.rs`、`src/login.rs`：后台接收/发现线程与进程内 Passport 扫码登录。
- `src/mirror/`、`src/camera/`：Media Foundation 解码与 D3D11 直出、覆盖窗口（`overlay.rs`）、音频、输入映射、独立应用选择器和诊断日志。
- `src/tray.rs`、`src/drop_shelf.rs`、`src/ui.rs`、`src/input.rs`：Win32 托盘、托盘快传小窗、WinUI 3 / Fluent 2 自绘组件与 IME 文本输入。
- `src/settings.rs`、`src/logger.rs`、`src/update.rs`、`src/autostart.rs`、`src/trust.rs`、`src/ble.rs`：设置持久化、2 MiB 轮转日志、更新检查、登录项、Windows Hello 与 BLE 扫描。

## 界面规范（WinUI 3 / Fluent 2）

面板使用 Fluent 字阶和控件状态，自定义浅色与深色主题。左侧导航始终可见，右侧内容区独立滚动。

| 元素 | 规格 |
| --- | --- |
| 字阶 | Caption 12/16 · Body 14/20 · BodyStrong 14/20 · Subtitle 20/28 SemiLight |
| 主面板 | 宽 576 DIP，高度根据工作区在 480 到 640 DIP 之间调整 |
| 左侧导航 | 宽 84 DIP，单项 64×62 DIP，选中项左侧有 3×24 DIP 指示条 |
| 通知应用 | 每行两项，搜索和底部操作区固定，按手机分别保存 |
| 按钮 / 卡片 | 按钮 32px 高、11px 左右内边距、7px 圆角。卡片 12px 圆角与 `CardStrokeColorDefault` 描边 |
| InfoBar / 状态栏 | InfoBar 最小 48px 高；底部状态栏 36px、28px 条目、1×14 分隔线 |
| 开关 | 40×20 轨道，滑块静止 12px / 悬停 14px / 按下 17×14（167ms），距活动边 3px |
| 滚动条 | 右侧 12px 覆盖式栏，静止 8px 滑块（最小 30px），悬停展开、离开收缩、2s 无操作淡出 |

所有颜色以 `0xAARRGGBB` 存储，经 `ui::argb()` 转为 GPUI 的 `0xRRGGBBAA`；`#RRGGBB` 字面量必须走 `ui::opaque()`。`rgb_literals_never_go_through_argb` 与 `text_stays_readable_on_every_background` 等无头测试锁定主题色与可读性回归。

品牌图标由 `scripts/generate-windows-icon.py` 生成：`assets/logo.png` 用于面板头部，`assets/icon.ico` 用于 exe 与托盘；其余界面图标为嵌入二进制的 SVG，单个 exe 即可运行。

## 构建与运行

依赖：Windows 11 x86_64、最新 stable Rust（MSVC 工具链）、CMake；Release 构建还需要 NASM（aws-lc-sys 汇编）。界面使用 `gpui 0.3` / `gpui_platform 0.3`。

构建必须通过 `build.ps1`：它用 `vswhere` 初始化 MSVC 环境、把 Cargo 产物定向到 ASCII 路径 `C:\mcl-target`、按 profile 切换 aws-lc-sys 汇编（debug 走 C 回退，release 启用汇编），并在重新链接前结束正在运行的 `MiConnectLite`。

```powershell
# debug 构建（无需 NASM）
powershell -ExecutionPolicy Bypass -File apps\desktop-gpui\build.ps1

# release 构建（需要 NASM 在 PATH）
powershell -ExecutionPolicy Bypass -File apps\desktop-gpui\build.ps1 -Release

# 构建并运行无头单元测试
powershell -ExecutionPolicy Bypass -File apps\desktop-gpui\build.ps1 -Test

# 清理 Cargo 产物
powershell -ExecutionPolicy Bypass -File apps\desktop-gpui\build.ps1 -Clean
```

产物输出到 `C:\mcl-target\debug\MiConnectLite.exe` 或 `C:\mcl-target\release\MiConnectLite.exe`。Release 构建无控制台窗口；需要诊断时可查看日志文件。

## 测试与门禁

在仓库根目录运行全量门禁（主 workspace + 本壳独立 workspace）：

```powershell
powershell -ExecutionPolicy Bypass -File gate.ps1
```

它执行主 workspace 的 `cargo fmt --all --check`、`cargo clippy --locked --workspace --all-targets -- -D warnings`、`cargo test --locked --workspace`，以及本目录的 `cargo fmt --all --check`、`cargo clippy --locked --all-targets --features headless-tests -- -D warnings`、`cargo test --locked --features headless-tests`。

2026-12-17 在 Windows 本机实测该门禁全部通过；壳测试 101 项中 97 项通过、4 项默认忽略（联网扫码 1 项，手动性能/HEVC 样本探测 3 项）。无头测试使用 GPUI `TestAppContext` 绘制真实 `RootView`，断言几何、主题与点击命中，不弹出真实窗口；测试进程把 `APPDATA` 指向临时目录，不会读写用户设置。

```powershell
cd apps\desktop-gpui
cargo test --locked --features headless-tests
```

离屏截图模式不激活窗口、跳过单实例检查、托盘与接收服务，可在常驻实例旁运行：

```powershell
C:\mcl-target\release\MiConnectLite.exe --screenshot pic
```

会在 `pic` 目录生成 `windows-{share,clipboard,account,settings,notification-apps,account-dark,send-to}.png`；README 中的 Windows 截图即由该模式生成。

## 首次联网放行与运行数据

安装版和便携版均可在「设置 → 接收目录 → 配置接收防火墙」中配置或撤销。本地开发构建可以在管理员 PowerShell 中从仓库根目录运行以下命令。

```powershell
.\tools\windows\setup-firewall.ps1 -Client 'C:\mcl-target\release\MiConnectLite.exe'
```

选择手机所在的可信局域网后，工具只为所选程序添加对应网卡、专用或公用网络类别及 IPv4 网段的 TCP 和 UDP 入站规则。它会停用匹配的 Windows 弹窗阻止规则，撤销时恢复。不会切换网络类别或为其他程序打开端口。

- 界面设置：`%APPDATA%\MiConnectLite\settings.json`
- 账号凭据与设备身份：`%APPDATA%\mcl\account.json`、`%APPDATA%\mcl\identity.json`
- CLI 配置与匿名设备密钥：`%APPDATA%\mcl\config.toml`、`%APPDATA%\mcl\device.key`
- 历史设备缓存：`%APPDATA%\mcl\peers.json`
- 通知订阅名单：`%APPDATA%\mcl\notification-apps.json`
- Windows Hello 私钥：`%APPDATA%\mcl\trust_rsa.key`
- 运行日志：`%LOCALAPPDATA%\MiConnectLite\miconnectlite.log`（2 MiB 轮转）

## 发布工作流

`.github/workflows/release.yml` 只负责标签发布：在推送 `v*` tag 或手动 `workflow_dispatch` 时运行，构建前校验标签（或手动输入的版本）与根 `Cargo.toml`、`apps/desktop-gpui/Cargo.toml` 的版本一致。`build-windows` job 在 `windows-latest` 上只执行 Release 构建、exe 校验与打包，并尝试离屏截图冒烟，不再跑 fmt / clippy / 测试；产物为 `MiConnectLite-<version>-windows-x86_64.zip` 与 `.sha256`。只有 tag 触发时 `release` job 才会把三平台产物和 `SHA256SUMS.txt` 发布到 GitHub Release；发布说明统一维护在根目录 [CHANGELOG.md](../../CHANGELOG.md)，由 `taiki-e/create-gh-release-action` 按标签版本读取对应章节创建 Release，再上传校验后的产物；发布前会统一 Windows 校验文件的 CRLF、用 `sha256sum --check` 校验全部压缩包；手动触发仅保留工作流 artifact。

完整检查只在本地通过 `gate.ps1` / `scripts/check-structure.sh` 执行，GitHub Actions 不随每次推送自动跑测试套件。
