param([ValidateSet('payload','installers')][string]$Phase)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$failure = 'EV_SIGN_TARGET_INVALID'
$privateDir = $null
$before = $null
try {
    . "$PSScriptRoot/windows-signing-common.ps1"
    if (!$Phase -or !$env:EV_ROOT) { throw 'phase' }
    $root = $env:EV_ROOT
    # The signing boundary has no caller-selected path or role.
    $roles = @(
        @{id='app'; path='payload/flat-studio.exe'}
        @{id='capture-helper'; path='review/flat_game_capture_helper.exe'}
        @{id='capture-hook'; path='review/VkLayerFlatStreamCapture.dll'}
        @{id='msi'; path='installers/flat-stream-x64.msi'}
        @{id='nsis'; path='installers/flat-stream-x64-setup.exe'}
    )
    $batch = if ($Phase -eq 'payload') { $roles[0..2] } else { $roles[3..4] }
    foreach ($role in $batch) {
        $file = Join-Path $root $role.path
        Assert-Binary $file $role.id
        $role.hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash
    }

    $failure = 'EV_SIGN_FAILED'
    $client = "$env:ProgramFiles\DigiCert\DigiCert One Signing Manager Tools\smctl.exe"
    $folder = New-Item -ItemType Directory -Path (Join-Path $env:RUNNER_TEMP ([Guid]::NewGuid().ToString('N')))
    $privateDir = $folder.FullName
    $acl = Get-Acl $folder.FullName
    $acl.SetAccessRuleProtection($true, $false)
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
        [Security.Principal.WindowsIdentity]::GetCurrent().User, 'FullControl',
        'ContainerInherit,ObjectInherit', 'None', 'Allow'))
    Set-Acl -LiteralPath $privateDir -AclObject $acl
    $env:SM_LOG_DIR = $privateDir
    $env:TMP = $env:TEMP = $privateDir
    $env:SM_CLIENT_CERT_FILE = Join-Path $privateDir 'client.p12'
    [IO.File]::WriteAllBytes($env:SM_CLIENT_CERT_FILE, [Convert]::FromBase64String($env:SM_CLIENT_CERT_FILE_B64))
    $env:SM_CLIENT_CERT_FILE_B64 = $null
    $before = @(Get-ChildItem Cert:\CurrentUser\My | ForEach-Object Thumbprint)
    & $client windows certsync --keypair-alias $env:SM_KEYPAIR_ALIAS *> $null
    if ($LASTEXITCODE -ne 0) { throw 'sync' }
    $certs = @(Get-ChildItem Cert:\CurrentUser\My | Where-Object {
        $_.Thumbprint -notin $before -and $_.HasPrivateKey -and
        $_.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256) -eq $env:FLAT_EV_SIGNER_SHA256
    })
    if ($certs.Count -ne 1) { throw 'selector' }
    foreach ($role in $batch) {
        $file = Join-Path $root $role.path
        Assert-RegularPath $file
        if ((Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash -ne $role.hash) { throw 'changed' }
        & $SignTool sign /sha1 $certs[0].Thumbprint /fd SHA256 /tr https://timestamp.digicert.com /td SHA256 $file *> $null
        if ($LASTEXITCODE -ne 0) { throw 'sign' }
    }
    $failure = $null
} catch {
    # Child output and provider diagnostics must stay local.
} finally {
    $env:SM_API_KEY = $env:SM_CLIENT_CERT_PASSWORD = $env:SM_CLIENT_CERT_FILE_B64 = $null
    $env:SM_CLIENT_CERT_FILE = $null
    try {
        # Other processes may add certificates meanwhile. Remove only the expected signer.
        if ($null -ne $before -and $env:FLAT_EV_SIGNER_SHA256) {
            Get-ChildItem Cert:\CurrentUser\My | Where-Object {
                $_.Thumbprint -notin $before -and
                $_.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256) -eq $env:FLAT_EV_SIGNER_SHA256
            } | ForEach-Object { Remove-Item -LiteralPath "Cert:\CurrentUser\My\$($_.Thumbprint)" -Force }
        }
    } catch { $failure = 'EV_SIGN_CLEANUP_FAILED' }
    try {
        if ($privateDir) { Remove-Item -LiteralPath $privateDir -Recurse -Force }
    } catch { $failure = 'EV_SIGN_CLEANUP_FAILED' }
}
if ($failure) { [Console]::WriteLine($failure); exit 1 }
exit 0
