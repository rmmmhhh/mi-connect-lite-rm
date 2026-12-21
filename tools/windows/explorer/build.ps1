[CmdletBinding()]
param([Parameter(Mandatory)][string] $Output)
$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath($Output)
$dir = Join-Path $root 'Package'
New-Item -ItemType Directory -Force $dir | Out-Null
$vswhere = 'C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe'
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$vc = Join-Path $vs "VC\Auxiliary\Build\vcvars64.bat"
$vars = & $env:ComSpec /d /c "call `"$vc`" >nul && set"
foreach ($entry in $vars) {
    if ($entry -match '^([^=]+)=(.*)$') { [Environment]::SetEnvironmentVariable($Matches[1], $Matches[2], 'Process') }
}
$common = @('/nologo','/std:c++20','/O2','/EHsc','/utf-8','/MT','/DUNICODE','/D_UNICODE')
& cl.exe @common "$PSScriptRoot\share.cpp" "/Fo$root\share.obj" "/Fe$dir\Share.exe" /link /SUBSYSTEM:WINDOWS windowsapp.lib shell32.lib ole32.lib
if ($LASTEXITCODE) { throw "Share build failed" }
& cl.exe @common /LD "$PSScriptRoot\command.cpp" "/Fo$root\command.obj" "/Fe$dir\Command.dll" /link "/DEF:$PSScriptRoot\command.def" "/IMPLIB:$root\command.lib" shell32.lib ole32.lib shlwapi.lib runtimeobject.lib
if ($LASTEXITCODE) { throw "Command build failed" }
Copy-Item "$PSScriptRoot\AppxManifest.xml" -Destination $dir -Force
Add-Type -AssemblyName System.Drawing
$logo = [Drawing.Image]::FromFile((Resolve-Path "$PSScriptRoot\..\..\..\apps\desktop-gpui\assets\logo.png").Path)
try {
    foreach ($item in @{Logo=50;Small=44;Tile=150}.GetEnumerator()) {
        $bitmap = [Drawing.Bitmap]::new($logo,$item.Value,$item.Value)
        $bitmap.Save((Join-Path $dir ($item.Key + '.png')),[Drawing.Imaging.ImageFormat]::Png)
        $bitmap.Dispose()
    }
} finally { $logo.Dispose() }
& makeappx.exe pack /d $dir /p "$root\MiConnectLite.Explorer.msix" /o
if ($LASTEXITCODE) { throw "Packaging failed" }
