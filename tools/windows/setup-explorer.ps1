# Per-user Explorer integration for the standalone Windows build.
[CmdletBinding()]
param(
    [string] $ExePath,
    [switch] $Remove
)
$ErrorActionPreference = 'Stop'
if (!$ExePath) { $ExePath = Join-Path $PSScriptRoot "MiConnectLite.exe" }
$exe = [IO.Path]::GetFullPath($ExePath)
$dir = [IO.Path]::GetDirectoryName($exe)
$relative = 'Software\Classes\AllFilesystemObjects\shell\MiConnectLite.SendToPhone'
$hkcu = [Microsoft.Win32.Registry]::CurrentUser
$link = Join-Path ([Environment]::GetFolderPath('SendTo')) '小米手机（MiConnectLite）.lnk'
$wsh = New-Object -ComObject WScript.Shell
if (Test-Path -LiteralPath $link) {
    $previous = $wsh.CreateShortcut($link)
    if ($previous.TargetPath -ne $exe -or $previous.Arguments -ne '--send-to') {
        throw '存在指向其他程序的同名快捷方式，已保留。'
    }
}
$old = $hkcu.OpenSubKey($relative)
if ($old) {
    try {
        if ($old.GetValue('MiConnectLitePath') -ne $exe) {
            throw '检测到其他安装位置的同名菜单，已保留。'
        }
    } finally { $old.Dispose() }
}
if ($Remove) {
    if ($old) { $hkcu.DeleteSubKeyTree($relative, $false) }
    if (Test-Path -LiteralPath $link) { Remove-Item -LiteralPath $link }
} else {
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw "找不到 $exe" }
    $shortcut = $wsh.CreateShortcut($link)
    $shortcut.TargetPath = $exe
    $shortcut.WorkingDirectory = $dir
    $shortcut.Arguments = '--send-to'
    $shortcut.IconLocation = "$exe,0"
    $shortcut.Description = '选择小米设备并发送文件'
    $shortcut.Save()
    $verb = $hkcu.CreateSubKey($relative)
    try {
        $verb.SetValue('MiConnectLitePath', $exe)
        $verb.SetValue('MUIVerb', '发送到手机（MiConnectLite）')
        $verb.SetValue('Icon', ('"{0}",0' -f $exe))
        $verb.SetValue('MultiSelectModel', 'Document')
        $verb.SetValue('NeverDefault', '')
        $command = $verb.CreateSubKey('command')
        try { $command.SetValue('', ('"{0}" --send-to "%1"' -f $exe)) }
        finally { $command.Dispose() }
    } finally { $verb.Dispose() }
}
if (-not ('MclExplorerRefresh' -as [type])) {
    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class MclExplorerRefresh {
    [DllImport("shell32.dll")]
    public static extern void SHChangeNotify(int eventId, uint flags, IntPtr first, IntPtr second);
}
"@
}
[MclExplorerRefresh]::SHChangeNotify(0x08000000, 0x1000, [IntPtr]::Zero, [IntPtr]::Zero)
