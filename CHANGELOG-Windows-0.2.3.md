## MiConnectLite-rm 0.2.3 · 互传接收修复

- 重复收到同名且内容完全相同的文件时，复用已有文件，避免生成「(1)」副本。
- 重复传输仍向手机确认接收成功，Windows 只对新保存的文件显示「已接收文件」通知。
- 同名但内容不同的文件继续分别保存。现有副本保留，可自行整理。

适用于 Windows 11 x64 和 Windows 10 22H2 x64。安装前请从托盘退出旧版。便携版请完整解压，保留同目录的 DLL。

[项目主页](https://github.com/rmmmhhh/mi-connect-lite-rm) · [原作者 CakeAL](https://github.com/CakeAL/mi-connect-lite)

安装包和主程序未签名。随包的 libde265 采用 LGPLv3 许可，对应源码见附件。
