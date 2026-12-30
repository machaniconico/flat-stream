$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -ne 5 -or $PSVersionTable.PSVersion.Minor -ne 1) { exit 1 }
$action, $path = $env:FLAT_CAPTURE_DATA -split "`n", 2
$drive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($path))
if ($drive.DriveType -ne 'Fixed' -or $drive.DriveFormat -notin 'NTFS','ReFS') { exit 1 }
$user = [Security.Principal.WindowsIdentity]::GetCurrent().User
$system = [Security.Principal.SecurityIdentifier]::new('S-1-5-18')
$slot = $action -eq 'slot'
if ($slot) {
    $item = [IO.FileInfo]::new($path)
} else {
    $item = [IO.DirectoryInfo]::new($path)
}
if ($action -eq 'create') {
    if ($item.Exists -or [IO.File]::Exists($path)) { exit 1 }
    $security = [Security.AccessControl.DirectorySecurity]::new()
    $security.SetAccessRuleProtection($true,$false)
    $security.SetOwner($user)
    foreach ($sid in @($user,$system)) {
        $security.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
            $sid,'FullControl','ContainerInherit, ObjectInherit','None','Allow'))
    }
    $item.Create($security)
}
$item.Refresh()
if (!$item.Exists -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { exit 1 }
$acl = $item.GetAccessControl()
$type = [Security.Principal.SecurityIdentifier]
if ($acl.GetOwner($type) -ne $user -or $acl.AreAccessRulesProtected -eq $slot) { exit 1 }
$seen = @{}
foreach ($rule in $acl.GetAccessRules($true,$true,$type)) {
    $sid = $rule.IdentityReference.Value
    if ($sid -notin $user.Value,$system.Value -or $rule.AccessControlType -ne 'Allow' -or
        $rule.FileSystemRights -ne 'FullControl' -or $rule.IsInherited -ne $slot -or
        $rule.PropagationFlags -ne 'None') { exit 1 }
    if (!$slot -and !($rule.InheritanceFlags -band [Security.AccessControl.InheritanceFlags]::ObjectInherit)) { exit 1 }
    $seen[$sid] = $true
}
if (!$seen[$user.Value] -or !$seen[$system.Value]) { exit 1 }
'OK'
