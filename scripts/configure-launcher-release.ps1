param(
    [Parameter(Mandatory = $true)][string]$Version,
    [string]$BuildDirectory = 'build'
)

$ErrorActionPreference = 'Stop'
cmake -S launcher -B $BuildDirectory -G Ninja -DCMAKE_BUILD_TYPE=Release "-DXSEMU_LAUNCHER_VERSION:STRING=$Version" -DXSEMU_DEV_TOOLS=OFF -DXSEMU_DEV_BUSY_MARKER=OFF
if ($LASTEXITCODE -ne 0) { throw "Launcher configure failed for version $Version" }
$cache = Get-Content (Join-Path $BuildDirectory 'CMakeCache.txt')
if ($cache -notcontains "XSEMU_LAUNCHER_VERSION:STRING=$Version") { throw "Launcher version did not round-trip: $Version" }
if ($cache -notcontains 'XSEMU_DEV_BUSY_MARKER:BOOL=OFF') { throw 'Release launcher enables the internal busy marker' }
