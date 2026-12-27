**MiConnectLite-rm 0.2.4 基于原作者 [CakeAL 的 MiConnectLite v0.3.0](https://github.com/CakeAL/mi-connect-lite/releases/tag/v0.3.0) 更新修改。** 本次将上游的通知中心、设备发现、快传和投屏改进整合到 Windows 多设备版，保留了按设备选择应用、右键发送、局域网接收配置和 HEVC 软件解码。

[下载 Windows x64 安装包](https://github.com/rmmmhhh/mi-connect-lite-rm/releases/download/0.2.4/MiConnectLite-0.2.4-windows-x86_64-setup.exe) · [下载便携版 ZIP](https://github.com/rmmmhhh/mi-connect-lite-rm/releases/download/0.2.4/MiConnectLite-0.2.4-windows-x86_64.zip) · [SHA-256 校验文件](https://github.com/rmmmhhh/mi-connect-lite-rm/releases/download/0.2.4/SHA256SUMS.txt)

## 升级后先看这两处

- **手机通知已移到「通知 → 通知设置」顶部。** 点击「设备与应用」，选择手机，再点「选应用」。保存或取消后会回到通知设置。已有名单继续使用，关闭同步时也能编辑。
- **默认仅同账号设备可发现电脑。** 跨账号或未登录互传时，请在可信局域网中打开「设置 → 设备与隐私 → 允许所有人发现」。需要逐次确认收件时，在「通知 → 通知设置」打开「接收文件需电脑端批准」。

## 本次更新

- **通知中心**　按类别查看历史通知，直接处理文件接收请求或打开已接收文件。可选自绘通知、Windows 系统通知或关闭提醒，支持分类提示音和自绘通知停留时间。
- **文件互传**　更新接收应答、重试确认、传输保活和服务停止逻辑。保留 0.2.3 的重复文件处理，同名同内容复用已有文件，仅新保存的文件触发完成通知。同名但内容不同的文件分别保留。
- **多设备快传**　拖动文件时可直接放到目标设备卡片。设备较多时先选择目标再投放，首选设备离线时不会自动改发给其他设备。
- **投屏与相机**　新增投屏导航、可折叠工具栏、音量记忆和断线重连，更新相机重连与鼠标操作。系统无法创建 HEVC 解码器时可使用随包的软件解码器。
- **设备与隐私**　支持选择手机端显示的电脑类型。默认广播名使用 Windows 计算机名，已自定义的名称保留。

## 安装与已知问题

适用于 Windows 11 x64 和 Windows 10 22H2 x64。升级前请从托盘退出旧版。安装后桌面只放一个启动器，分享给其他人请发送安装包。便携版需完整解压，保留同目录的 DLL。

**Windows 10 模拟器下投屏仍有已知问题。** 此前在 Windows 10 22H2 的 QEMU 虚拟机中，手机允许投屏后电脑没有显示画面。本版未在该虚拟机或实体 Windows 10 电脑上重新验证投屏。

本项目为非官方修改版。安装包及主程序未签名，Windows 11 可选共享扩展若无法安装，可按 Shift + F10 使用经典右键菜单。libde265 1.1.3 采用 LGPLv3 许可，对应源码随本次发布提供。

[查看使用说明和界面预览](https://github.com/rmmmhhh/mi-connect-lite-rm/tree/0.2.4#界面预览) · [原作者项目](https://github.com/CakeAL/mi-connect-lite)
