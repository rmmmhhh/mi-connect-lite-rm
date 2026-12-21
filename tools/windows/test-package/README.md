# 构建 Windows 多设备测试包

在 Windows 11 x64 上安装 Rust stable、Visual Studio C++ x64 生成工具、Windows SDK、CMake 和 NASM。确保可使用 .NET Framework 的 csc.exe。在仓库根目录用 PowerShell 运行以下命令。

```powershell
./apps/desktop-gpui/build.ps1 -Release -Test
./tools/windows/test-package/build.ps1
```

脚本默认使用 C:\mcl-target\release\MiConnectLite.exe。可以用 -Client 指定其他客户端，用 -Runtime 指定 Visual Studio Redist 中的 x64 vcruntime140.dll。发布前请确认有权分发所使用的运行库。

生成的 EXE 位于 target/windows-test。打包脚本在独立目录试解压并核对每个文件的 SHA-256。测试程序不会在此步骤写入注册表或安装扩展。

分发时只需要发送 EXE。它包含客户端、运行库、资源管理器扩展、MIT 许可证和测试说明。当前版本未签名，Windows 11 共享扩展需要用户主动勾选，安装失败不影响经典菜单。详见[测试说明](测试说明.txt)。
