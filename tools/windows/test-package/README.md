# 构建 Windows 多设备测试包

在 Windows 11 x64 上安装 Rust stable、Visual Studio C++ x64 生成工具、Windows SDK、CMake 和 NASM。确保可使用 .NET Framework 的 csc.exe。在仓库根目录用 PowerShell 运行以下命令。

```powershell
./apps/desktop-gpui/build.ps1 -Release -Test
./tools/windows/test-package/build.ps1
```

脚本默认使用 C:\mcl-target\release\MiConnectLite.exe。可以用 -Client 指定其他客户端，用 -Runtime 指定 Visual Studio Redist 中的 x64 vcruntime140.dll。发布前请确认有权分发所使用的运行库。

安装包（*-setup.exe）、便携包（*.zip）和各自的 SHA-256 校验文件位于 `target/windows-test`。打包脚本在独立目录试解压并核对每个文件的 SHA-256。测试程序不会在此步骤写入注册表或安装扩展。

安装版只需分发以 -setup.exe 结尾的文件。桌面上的 MiConnectLite.exe 是独立编译的启动器，会把参数转交给 %LOCALAPPDATA%\Programs\MiConnectLite 下的主程序。请勿单独分发启动器。安装包包含客户端、运行库、资源管理器扩展、MIT 许可证和测试说明。当前版本未签名，Windows 11 共享扩展需要用户主动勾选，安装失败不影响经典菜单。详见[测试说明](测试说明.txt)。

## Windows 10 兼容测试

目标为 Windows 10 22H2 x64。安装器根据系统构建号选择菜单，低于 22000 时仅显示经典菜单，不调用 MSIX 安装命令。便携 ZIP 包含运行库和经典菜单脚本，不包含 MSIX。两个包使用同一份客户端。在 Windows 10 专业版 22H2 x64（19045.6456）虚拟机中，已验证扫码登录、同账号设备连接、文件和文件夹的右键选择窗口。实际文件传输、剪贴板内容同步和通知投递需单独验证。

在干净的 Windows 10 22H2 x64 上检查以下项目。

1. 运行安装器，确认没有 Windows 11 扩展选项。确认桌面只新增 MiConnectLite.exe，双击后检查托盘、打开面板及退出。
2. 右键单个文件与文件夹，确认可以选择目标设备，取消时不会发送。
3. 使用两台已授权的手机检查剪贴板和按设备选择的通知。验证被取消勾选的应用不会显示通知。
4. 退出，移除经典菜单，确认便携包解压后可以独立运行。

Windows 10 22H2 虚拟机投屏验证中，手机已返回配置，但未显示视频画面。实体 Win10 电脑尚待验证。

## 右键发送回归测试

1. 从托盘退出客户端，确认没有残留进程。保留原安装目录和已有的可选 MSIX 文件。
2. 以管理员身份启动安装器，勾选经典菜单并点击「安装并运行」。安装器会让桌面资源管理器启动客户端，避免管理员进程接收不到普通权限的文件请求。未选择共享扩展时，不校验或写入目录里的 MSIX。
3. 在普通权限的文件资源管理器里分别右键选择文件和文件夹，确认常驻客户端显示所选内容及附近设备。关闭窗口，确认没有发送文件。
4. 若手动以管理员身份运行过客户端，请先从托盘退出，再普通双击启动。
