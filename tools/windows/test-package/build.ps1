# Build the unsigned test installer from an already built GPUI client.
[CmdletBinding()]
param(
    [string] $Client = 'C:\mcl-target\release\MiConnectLite.exe',
    [string] $Output,
    [string] $Runtime,
    [ValidatePattern('^[0-9]+\.[0-9]+\.[0-9]+([-+][a-zA-Z0-9.-]+)?$')]
    [string] $Version = '0.2.2'
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot/../../..").Path
$Client = (Resolve-Path -LiteralPath $Client).Path
if (!$Output) { $Output = Join-Path $repo "target/windows-test" }
$Output = [IO.Path]::GetFullPath($Output)
New-Item -ItemType Directory -Force -Path $Output | Out-Null
if (!$Runtime) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
    $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    $Runtime = Get-Item "$vs/VC/Redist/MSVC/*/x64/*/vcruntime140.dll" |
        Sort-Object { [version]$_.Directory.Parent.Parent.Name } -Descending |
        Select-Object -First 1 -ExpandProperty FullName
}
if (!$Runtime -or (Get-AuthenticodeSignature -FilePath $Runtime).Status -ne 'Valid') {
    throw 'Specify a signed x64 Visual C++ redistributable vcruntime140.dll with -Runtime.'
}
$work = (New-Item -ItemType Directory -Path (Join-Path $Output ([guid]::NewGuid().ToString('N')))).FullName
& "$PSScriptRoot/../explorer/build.ps1" -Output "$work/Explorer"
$launcher = Join-Path $work 'DesktopLauncher.exe'
& "$env:windir/Microsoft.NET/Framework64/v4.0.30319/csc.exe" /nologo /optimize+ /target:winexe /platform:x64 /r:System.Windows.Forms.dll "/win32icon:$repo\apps\desktop-gpui\assets\icon.ico" "/out:$launcher" "$PSScriptRoot\Launcher.cs"
if ($LASTEXITCODE) { throw 'Desktop launcher build failed' }
$fwResource = "/resource:$PSScriptRoot\..\setup-firewall.ps1,LanReceive.ps1"
$payload = [ordered]@{
    'MiConnectLite.exe' = $Client
    'vcruntime140.dll' = $Runtime
    'libde265.dll' = Join-Path (Split-Path $Client) 'libde265.dll'
    'libde265-COPYING.txt' = Join-Path (Split-Path $Client) 'libde265-COPYING.txt'
    'MiConnectLite.Explorer.msix' = "$work/Explorer/MiConnectLite.Explorer.msix"
    'LICENSE.txt' = "$repo/LICENSE"
    '使用说明.txt' = "$PSScriptRoot/测试说明.txt"
}
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$archive = Join-Path $work 'Payload.zip'
$zip = [IO.Compression.ZipFile]::Open($archive, [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($item in $payload.GetEnumerator()) {
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $item.Value, $item.Key) | Out-Null
    }
} finally { $zip.Dispose() }
$out = Join-Path $Output "MiConnectLite-$Version-windows-x86_64-setup.exe"
& "$env:windir/Microsoft.NET/Framework64/v4.0.30319/csc.exe" /nologo /optimize+ /target:winexe /platform:x64 /r:System.Drawing.dll /r:System.Windows.Forms.dll "/win32manifest:$PSScriptRoot\app.manifest" "/win32icon:$repo\apps\desktop-gpui\assets\icon.ico" "/out:$out" "/resource:$archive,Payload.zip" "/resource:$launcher,DesktopLauncher.exe" $fwResource "$PSScriptRoot\TestPack.cs" /r:System.IO.Compression.dll
if ($LASTEXITCODE) { throw 'Installer build failed' }
$test = Start-Process -FilePath $out -WorkingDirectory $work -ArgumentList '--verify-package' -WindowStyle Hidden -Wait -PassThru
if ($test.ExitCode) { throw "Installer verification failed: $($test.ExitCode)" }
$desktop = Join-Path $work 'VerifyDesktop'
$entries = @(Get-ChildItem -LiteralPath $desktop -Force)
if ($entries.Count -ne 1 -or $entries[0].Name -ne 'MiConnectLite.exe' -or
    (Get-FileHash $launcher).Hash -ne (Get-FileHash $entries[0].FullName).Hash) {
    throw 'Expected only the launcher on the desktop'
}
foreach ($item in $payload.GetEnumerator()) {
    $extracted = Join-Path "$work/VerifyPayload" $item.Key
    if ((Get-FileHash $item.Value).Hash -ne (Get-FileHash $extracted).Hash) { throw "Mismatch: $extracted" }
}
# Portable bundle has no Appx dependency. Include the per-user classic menu helper.
$portable = Join-Path $Output "MiConnectLite-$Version-windows-x86_64.zip"
$files = @("$work/VerifyPayload/MiConnectLite.exe", "$work/VerifyPayload/vcruntime140.dll",
           "$work/VerifyPayload/libde265.dll", "$work/VerifyPayload/libde265-COPYING.txt",
           "$work/VerifyPayload/LICENSE.txt", "$work/VerifyPayload/使用说明.txt",
           "$PSScriptRoot/../setup-explorer.ps1")
Compress-Archive -LiteralPath $files -DestinationPath $portable -Force
$check = Join-Path $work 'VerifyPortable'
Expand-Archive -LiteralPath $portable -DestinationPath $check
foreach ($file in $files) {
    if ((Get-FileHash $file).Hash -ne (Get-FileHash (Join-Path $check (Split-Path $file -Leaf))).Hash) {
        throw "Portable package mismatch: $file"
    }
}
foreach ($file in @($out, $portable)) {
    $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
    $line = "$hash  $(Split-Path $file -Leaf)"
    Set-Content -LiteralPath "$file.sha256" -Encoding ascii -Value $line
    Write-Host $line
}
