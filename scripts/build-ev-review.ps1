$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
try {
    . "$PSScriptRoot/windows-signing-common.ps1"
    $tools = "$env:RUNNER_TEMP\ev-tools"
    $client = "$tools\smtools-windows-x64.msi"
    $sdk = "$tools\vulkansdk-windows.exe"
    foreach ($pair in @(@($client, $env:SM_TOOLS_SHA256), @($sdk, $env:VULKAN_SDK_SHA256))) {
        if ((Get-FileHash -LiteralPath $pair[0] -Algorithm SHA256).Hash -ne $pair[1]) { throw 'hash' }
    }
    $vs = "${env:ProgramFiles}\Microsoft Visual Studio\2022\Enterprise"
    Import-Module "$vs\Common7\Tools\Microsoft.VisualStudio.DevShell.dll" -WarningAction SilentlyContinue
    Enter-VsDevShell -VsInstallPath $vs -SkipAutomaticLocation -DevCmdArguments '-arch=x64 -host_arch=x64 -vcvars_ver=14.44 -winsdk=10.0.26100.0' *> $null
    if ($env:VCToolsVersion -notlike '14.44.*' -or $env:WindowsSDKVersion.TrimEnd('\') -ne '10.0.26100.0') { throw 'sdk' }
    foreach ($exe in @($SignTool, (Get-Command cl.exe).Source)) {
        $sig = Get-AuthenticodeSignature -LiteralPath $exe
        if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation,') { throw 'publisher' }
    }
    $env:VULKAN_SDK = "$tools\vulkan"
    $install = Start-Process $sdk -ArgumentList "--root `"$env:VULKAN_SDK`" --accept-licenses --default-answer --confirm-command install" -PassThru -Wait
    if ($install.ExitCode -ne 0) { throw 'vulkan' }
    $install = Start-Process msiexec.exe -ArgumentList "/i `"$client`" /quiet /norestart" -PassThru -Wait
    if ($install.ExitCode -ne 0) { throw 'ksp' }
    & "$PSScriptRoot/../crates/flat-capture/native/game-capture/build-fixtures.ps1" -OutDir "$env:CARGO_TARGET_DIR\release" *> $null
} catch { [Console]::WriteLine('EV_SIGN_FAILED'); exit 1 }
