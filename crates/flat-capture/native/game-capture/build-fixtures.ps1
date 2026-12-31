[CmdletBinding()]
param([Parameter(Mandatory)][string]$OutDir)
$ErrorActionPreference = 'Stop'
if ($OutDir -notmatch '^[A-Za-z]:[\\\\/]') { throw 'Absolute output directory required' }
if (!$env:VULKAN_SDK -or !(Get-Command cl.exe -ErrorAction SilentlyContinue)) {
    throw 'Run from a Visual Studio developer shell with Vulkan SDK'
}
$lib = if ($env:VSCMD_ARG_TGT_ARCH -eq 'x86') { 'Lib32' } else { 'Lib' }
$include = Join-Path $env:VULKAN_SDK 'Include'
$loader = Join-Path $env:VULKAN_SDK "$lib\vulkan-1.lib"
$null = [IO.Directory]::CreateDirectory($OutDir)
Push-Location $OutDir
try {
    function Build-FixtureTarget([string]$Name, [string[]]$Sources, [string[]]$Options) {
        $files = @($Sources | ForEach-Object { Join-Path $PSScriptRoot $_ })
        $argsList = @('/nologo','/std:c++20','/EHsc','/MD','/O2','/permissive-','/W4','/utf-8',"/I$include","/Fe:$Name")
        $ErrorActionPreference = "Continue"
        $log = & cl.exe @argsList @files @Options d3d12.lib dxgi.lib user32.lib advapi32.lib 2>&1
        if ($LASTEXITCODE -ne 0) {
            foreach ($line in $log) {
                if ("$line" -match '\b(?:C|LNK)\d{4}\b') { Write-Host $Matches[0] }
            }
            throw "Fixture build failed ($Name)"
        }
    }
    Build-FixtureTarget 'flat_game_capture_native_fixture.exe' @('broker.cpp') @()
    Build-FixtureTarget 'flat_game_capture_producer.exe' @('producer.cpp','vulkan.cpp') @($loader)
    Build-FixtureTarget 'VkLayerFlatStreamCapture.dll' @('layer.cpp') @('/LD')
} finally {
    Pop-Location
}
