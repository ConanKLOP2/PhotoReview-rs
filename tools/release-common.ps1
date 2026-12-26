# W10 release helpers, Windows PowerShell 5.1. No ambient working-directory lookup.
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
function Read-ReleasePin([string]$Path) {
    $pin = [IO.File]::ReadAllText($Path).Trim()
    if ($pin -cnotmatch '\A[0-9a-fA-F]{64}\z') { throw "Missing/invalid reviewed SHA-256 pin: $Path" }
    return $pin
}
function Assert-ReleaseHash([string]$Path, [string]$Pin) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "Missing release file: $Path" }
    if ((Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -ne $Pin) { throw "SHA-256 mismatch: $Path" }
}
function Assert-ReleaseTag([string]$Tag) {
    if ($Tag -cnotmatch '\Av(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\z') { throw 'Invalid release tag: expected canonical ASCII vX.Y.Z' }
    foreach ($part in $Tag.Substring(1).Split('.')) {
        $number = 0
        if (-not [int]::TryParse($part, [ref]$number) -or $number -gt 65535) { throw 'Release component exceeds Win32 version range' }
    }
}
# The lens database that ships beside the exe: the unchanged data files, their licence and their source.
function Get-ReleaseLensData([string]$Root) {
    $map = @{ 'Lensfun/COPYING.CC_BY-SA_3.0'='assets/lensfun/COPYING.CC_BY-SA_3.0'; 'Lensfun/SOURCE.md'='assets/lensfun/SOURCE.md' }
    $files = @(Get-ChildItem -LiteralPath (Join-Path $Root 'assets/lensfun/db') -File -Filter '*.xml')
    if ($files.Count -eq 0) { throw 'Missing release input: assets/lensfun/db/*.xml' }
    foreach ($file in $files) { $map["Lensfun/db/$($file.Name)"] = "assets/lensfun/db/$($file.Name)" }
    return $map
}
# The licence files of the AI runtime, taken from the pinned packages by fetch-release-native.ps1: shipped name = package entry.
function Get-ReleaseAiLicences([string]$Runtime) {
    if ($Runtime -ceq 'onnxruntime') { return @{ 'onnxruntime-LICENSE.txt'='LICENSE'; 'onnxruntime-ThirdPartyNotices.txt'='ThirdPartyNotices.txt' } }
    if ($Runtime -ceq 'directml') { return @{ 'DirectML-LICENSE.txt'='LICENSE.txt'; 'DirectML-LICENSE-CODE.txt'='LICENSE-CODE.txt'; 'DirectML-ThirdPartyNotices.txt'='ThirdPartyNotices.txt' } }
    return @{}
}
function Expand-ReleaseArchive([string]$Package, [string]$Destination) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $root = [IO.Path]::GetFullPath($Destination).TrimEnd('\') + '\'
    $zip = [IO.Compression.ZipFile]::OpenRead($Package)
    try {
        $seen = @{}
        # Validate ALL names before writing even one entry (including NTFS ADS / drive names).
        foreach ($entry in $zip.Entries) {
            $name = $entry.FullName.Replace('\', '/')
            if ($name -match '(^/|:|(^|/)\.\.(/|$))' -or $name -match '[. ](/|$)') { throw "Unsafe archive entry: $name" }
            $full = [IO.Path]::GetFullPath((Join-Path $Destination $name))
            if (-not $full.StartsWith($root, [StringComparison]::OrdinalIgnoreCase) -or $seen.ContainsKey($full)) { throw "Unsafe/duplicate archive entry: $name" }
            $seen[$full] = $true
        }
        foreach ($entry in $zip.Entries) {
            $full = [IO.Path]::GetFullPath((Join-Path $Destination $entry.FullName))
            if ($entry.FullName.EndsWith('/') -or $entry.FullName.EndsWith('\')) { [void][IO.Directory]::CreateDirectory($full); continue }
            [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($full))
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $full, $false)
        }
    } finally { $zip.Dispose() }
}
function Remove-ReleaseScratch([string]$Path, [string]$Parent) {
    $resolved = [IO.Path]::GetFullPath($Path)
    $prefix = [IO.Path]::GetFullPath($Parent).TrimEnd('\') + '\'
    if (-not $resolved.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) { throw 'Unsafe scratch cleanup path' }
    if (Test-Path -LiteralPath $resolved) { Remove-Item -LiteralPath $resolved -Recurse -Force }
}
