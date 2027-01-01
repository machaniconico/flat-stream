param([string]$Path, [string]$Role)
$ErrorActionPreference = 'Stop'
try {
    . "$PSScriptRoot/windows-signing-common.ps1"
    Assert-Binary $Path $Role
    & $SignTool verify /pa /all /tw $Path *> $null
    if ($LASTEXITCODE -ne 0) { throw 'verify' }
    Add-Type -Path "$PSScriptRoot/EmbeddedSignature.cs" -ReferencedAssemblies @(
        'System.Runtime.InteropServices', 'System.Security.Cryptography',
        [Security.Cryptography.Pkcs.SignedCms].Assembly.Location,
        'System.Formats.Asn1', 'System.Collections.NonGeneric', 'System.Collections', 'System.Linq'
    ) -WarningAction Stop
    $pin = [EmbeddedSignature]::Inspect($Path, $Role)
    [Console]::WriteLine((@{
        exitCode = 0
        formatOk = $true
        embedded = $true
        primaryCount = 1
        signerSha256 = $pin
        codeSigningEku = $true
        evPolicy = $true
        fileDigestSha256 = $true
        trustedRfc3161Sha256 = $true
    } | ConvertTo-Json -Compress))
} catch { exit 1 }
