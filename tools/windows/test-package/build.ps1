# Build the unsigned test installer from an already built GPUI client.
[CmdletBinding()]
param(
    [string] $Client = 'C:\mcl-target\release\MiConnectLite.exe',
    [string] $Output = (Join-Path $PSScriptRoot '../../../target/windows-test'),
    [string] $Runtime
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot/../../..").Path
$Client = (Resolve-Path -LiteralPath $Client).Path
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
$payload = [ordered]@{
    'MiConnectLite.exe' = $Client
    'vcruntime140.dll' = $Runtime
    'MiConnectLite.Explorer.msix' = "$work/Explorer/MiConnectLite.Explorer.msix"
    'LICENSE.txt' = "$repo/LICENSE"
    '测试说明.txt' = "$PSScriptRoot/测试说明.txt"
}
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = Join-Path $work 'Payload.zip'
$zip = [IO.Compression.ZipFile]::Open($archive, [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($item in $payload.GetEnumerator()) {
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $item.Value, $item.Key) | Out-Null
    }
} finally { $zip.Dispose() }
$out = Join-Path $Output 'MiConnectLite-Test-0.2.1-win-x64.exe'
& "$env:windir/Microsoft.NET/Framework64/v4.0.30319/csc.exe" /nologo /optimize+ /target:winexe /platform:x64 /r:System.Drawing.dll /r:System.Windows.Forms.dll "/win32manifest:$PSScriptRoot\app.manifest" "/win32icon:$repo\apps\desktop-gpui\assets\icon.ico" "/out:$out" "/resource:$archive,Payload.zip" "$PSScriptRoot\TestPack.cs" /r:System.IO.Compression.dll
if ($LASTEXITCODE) { throw 'Installer build failed' }
$test = Start-Process -FilePath $out -WorkingDirectory $work -ArgumentList '--verify-package' -WindowStyle Hidden -Wait -PassThru
if ($test.ExitCode) { throw 'Installer extraction failed' }
foreach ($item in $payload.GetEnumerator()) {
    $extracted = Join-Path "$work/VerifyPayload" $item.Key
    if ((Get-FileHash $item.Value).Hash -ne (Get-FileHash $extracted).Hash) { throw "Mismatch: $extracted" }
}
Get-FileHash -LiteralPath $out
