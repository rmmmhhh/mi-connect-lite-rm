param([string]$Output='C:\mcl-target\release')
$ErrorActionPreference='Stop'
$work=Join-Path $env:TEMP ('mcl-de265-'+[guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work |Out-Null
Invoke-WebRequest 'https://codeload.github.com/strukturag/libde265/tar.gz/refs/tags/v1.1.3' -UseBasicParsing -OutFile "$work/src.tgz"
if((Get-FileHash "$work/src.tgz").Hash -ne '189BAA08FD6D2DD34DB099DE411BD6B2E6BD5EB88E81236A3D0FA3826B9715C4'){throw 'Unexpected libde265 source'}
tar xf "$work/src.tgz" -C $work
if($LASTEXITCODE){throw 'Extract failed'}
cmake -S "$work/libde265-1.1.3" -B "$work/out" -A x64 -DENABLE_SDL=OFF -DENABLE_DECODER=OFF -DENABLE_AVX512=OFF -DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded
if($LASTEXITCODE){throw 'CMake configure failed'}
cmake --build "$work/out" --config Release --parallel 6
if($LASTEXITCODE){throw 'Build failed'}
New-Item -ItemType Directory -Force -Path $Output |Out-Null
Copy-Item "$work/out/libde265/Release/libde265.dll" $Output -Force
Copy-Item "$work/libde265-1.1.3/COPYING" "$Output/libde265-COPYING.txt" -Force
