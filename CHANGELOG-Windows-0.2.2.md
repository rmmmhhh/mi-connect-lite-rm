## MiConnectLite-rm 0.2.2 · Windows 多设备正式版

适用于 Windows 11 x64 和 Windows 10 22H2 x64。推荐下载 **MiConnectLite-0.2.2-windows-x86_64-setup.exe**。升级前请从托盘退出旧版。便携版请完整解压 ZIP，保留同目录的 DLL。

### 更新说明

- **拖拽快传**　改用 Windows 系统拖放状态识别桌面及资源管理器的文件拖动，减少空白框选误弹。浮窗统一圆角，目标栏只显示设备名称。
- **投屏与手机相机**　优先使用系统解码器。无法创建系统 HEVC 解码器时，自动尝试随附的 libde265 软件解码，支持 8 位和 10 位 4:2:0 视频。
- **关于与更新**　设置页可打开本项目、原作者项目和本版更新说明。更新检查改用本仓库的最新正式发布。
- **安装与升级**　兼容更多旧版桌面启动器。安装版会备份识别到的旧程序，保留不认识的同名文件。

### 使用提示

- 支持多设备切换、跨设备剪贴板、按手机选择通知应用和资源管理器右键发送。文件接收受阻时，可在「设置 → 接收目录」为可信网络配置防火墙。
- 软件解码会增加 CPU 占用。此前 Windows 10 虚拟机中出现过允许投屏后没有画面的情况，本版已验证 HEVC 样片解码，尚未确认全部手机和虚拟机上的端到端投屏效果。
- 安装包和程序未签名，Windows 11 共享扩展可选。下载后可使用 SHA256SUMS.txt 核对文件。

[Windows 多设备版项目](https://github.com/rmmmhhh/mi-connect-lite-rm/tree/feature/windows-multi-device) · [原作者 CakeAL 的项目](https://github.com/CakeAL/mi-connect-lite) · [libde265 1.1.3](https://github.com/strukturag/libde265/tree/v1.1.3)

本版基于上游 v0.2.1 开发，非小米官方产品。随包动态加载的 libde265 由 struktur AG 等贡献者开发，采用 LGPLv3 许可。对应源码见附件 libde265-1.1.3.tar.gz，构建脚本见 tools/windows/test-package/build-hevc.ps1。
