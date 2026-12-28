**MiConnectLite-rm 0.2.5 · Windows 多设备正式版**

这次更新修复了右键发送无响应、面板顶部白条和设置页按钮溢出。Windows 11 和 Windows 10 22H2 均提供 x64 版本。

**[下载安装包 EXE](https://github.com/rmmmhhh/mi-connect-lite-rm/releases/download/0.2.5/MiConnectLite-0.2.5-windows-x86_64-setup.exe)**　·　[下载便携版 ZIP](https://github.com/rmmmhhh/mi-connect-lite-rm/releases/download/0.2.5/MiConnectLite-0.2.5-windows-x86_64.zip)　·　[SHA-256 校验文件](https://github.com/rmmmhhh/mi-connect-lite-rm/releases/download/0.2.5/SHA256SUMS.txt)

## 右键发送没有反应时如何升级

1. 从托盘退出旧版，下载并运行上方的 **EXE 安装包**。便携版不包含 Windows 11 共享扩展。
2. 如果看到「修复旧版右键与共享扩展」，保留勾选并用当前账号确认 Windows 管理员权限。已安装兼容扩展的电脑无需重复注册。
3. 右键点选一个本地文件，选择「发送到手机（MiConnectLite）」，在弹出的窗口里选择接收设备。Windows 10 或系统不允许安装未签名扩展时，可安装经典右键菜单，使用 Shift + F10 打开。

## 本次更新

- **右键发送**　修复 Windows 11 一级右键菜单和「共享」仍指向桌面旧目录，点击后没有弹出设备选择窗口的问题。安装器会识别当前用户已注册的旧扩展，默认勾选修复。
- **界面动画**　面板开合、导航切换、开关和滚动条可在动画中途平滑换向。减轻切页闪白，修复面板顶边露出白条的问题。关闭 Windows 动画效果后，重新打开面板即可跳过动画。
- **通知与快传**　快传浮窗和自绘通知淡入，传输进度条平滑更新。多条通知同时出现时，窗口高度会随卡片数量调整。
- **设置页**　长日志路径在中间省略，保留盘符和文件名。「打开日志文件」按钮保持完整，更新操作在空间不足时自动换行。

## 安装与已知问题

安装包、主程序和可选的 Windows 11 扩展均未签名。便携版请完整解压，保留同目录下的运行库。已知 Windows 10 22H2 的 QEMU 虚拟机在手机允许投屏后可能仍没有画面，实体 Windows 10 电脑上的投屏效果尚未验证。

本项目为非官方 Windows 多设备版，基于原作者 [CakeAL 的 MiConnectLite v0.3.0](https://github.com/CakeAL/mi-connect-lite/releases/tag/v0.3.0) 修改。随包的 libde265 1.1.3 使用 LGPLv3 许可，对应源码随本次发布提供。

[使用说明与界面预览](https://github.com/rmmmhhh/mi-connect-lite-rm/tree/0.2.5#界面预览) · [原作者项目](https://github.com/CakeAL/mi-connect-lite)
