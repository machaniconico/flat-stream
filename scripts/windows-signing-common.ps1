$SignTool = "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.0.26100.0\x64\signtool.exe"

function Assert-RegularPath([string]$Path) {
    $file = [IO.FileInfo]::new($Path)
    if (!$file.Exists -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'file' }
    for ($parent = $file.Directory; $parent; $parent = $parent.Parent) {
        if ($parent.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'reparse' }
    }
}

function Assert-Binary([string]$Path, [string]$Role) {
    Assert-RegularPath $Path
    if ($Role -eq 'msi') {
        $installer = New-Object -ComObject WindowsInstaller.Installer
        try {
            $db = $installer.OpenDatabase($Path, 0)
            $summary = $db.SummaryInformation(0)
            if ($summary.Property(7) -cnotmatch '^x64;') { throw 'architecture' }
        } finally {
            foreach ($object in @($summary, $db, $installer)) {
                if ($null -ne $object) { $null = [Runtime.InteropServices.Marshal]::FinalReleaseComObject($object) }
            }
        }
        return
    }
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        if ($reader.ReadUInt16() -ne 0x5a4d) { throw 'dos' }
        $reader.BaseStream.Position = 60
        $reader.BaseStream.Position = $reader.ReadUInt32()
        if ($reader.ReadUInt32() -ne 0x4550) { throw 'pe' }
        $arch = $reader.ReadUInt16()
        if ($arch -ne 0x8664 -and !($Role -eq 'nsis' -and $arch -eq 0x14c)) { throw 'architecture' }
        $reader.BaseStream.Position += 16
        if ([bool]($reader.ReadUInt16() -band 0x2000) -ne ($Role -eq 'capture-hook')) { throw 'dll' }
    } finally { $reader.Dispose() }
}
