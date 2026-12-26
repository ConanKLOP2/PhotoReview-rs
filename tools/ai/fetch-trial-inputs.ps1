<# Downloads the models and runtime DLLs of the AI trial listed in trial-inputs.json, and checks size and SHA-256.
   Without -IUnderstandThisDownloads it only lists them. -Out is a folder outside any repository. #>
[CmdletBinding()]
param([Parameter(Mandatory = $true)][string]$Out, [switch]$IUnderstandThisDownloads)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$catalog = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'trial-inputs.json') -Raw | ConvertFrom-Json

$root = [IO.Path]::GetFullPath($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Out))
for ($folder = $root; $folder; $folder = [IO.Path]::GetDirectoryName($folder)) {
    if (Test-Path -LiteralPath (Join-Path $folder '.git')) { throw "-Out must be outside any repository: $folder holds .git" }
}

$total = 0L
foreach ($item in $catalog.downloads) {
    $total += [long]$item.bytes
    Write-Output ('{0,-28} {1,8:N1} MB  {2}' -f $item.file, ($item.bytes / 1MB), $item.url)
}
Write-Output ('Total: {0:N0} MB into {1}' -f ($total / 1MB), $root)
if (-not $IUnderstandThisDownloads) {
    Write-Output 'Nothing was downloaded. Run again with -IUnderstandThisDownloads.'
    exit 1
}

function Test-Pinned([string]$Path, $Pin) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $false }
    if ((Get-Item -LiteralPath $Path).Length -ne [long]$Pin.bytes) { return $false }
    if (-not $Pin.sha256) { return $true }
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -eq $Pin.sha256
}

[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
Add-Type -AssemblyName System.IO.Compression.FileSystem
$downloads = Join-Path $root 'downloads'
foreach ($name in 'downloads', 'models', 'runtime') { [void][IO.Directory]::CreateDirectory((Join-Path $root $name)) }

foreach ($item in $catalog.downloads) {
    $folder = 'models'
    if ($item.extract) { $folder = 'downloads' }
    $target = Join-Path (Join-Path $root $folder) $item.file
    if (-not (Test-Pinned $target $item)) {
        $part = "$target.part"
        Write-Output "Downloading $($item.file)"
        Invoke-WebRequest -Uri $item.url -OutFile $part -UseBasicParsing
        if (-not (Test-Pinned $part $item)) {
            Remove-Item -LiteralPath $part -Force -Confirm:$false
            throw "$($item.file): size or SHA-256 differs from trial-inputs.json"
        }
        Move-Item -LiteralPath $part -Destination $target -Force
    }
    if (-not $item.extract) { continue }
    $archive = [IO.Compression.ZipFile]::OpenRead($target)
    try {
        foreach ($member in $item.extract) {
            $to = Join-Path $root $member.to
            if (Test-Pinned $to $member) { continue }
            $entry = $archive.GetEntry($member.entry)
            if (-not $entry) { throw "$($item.file): no entry $($member.entry)" }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $to, $true)
            if (-not (Test-Pinned $to $member)) { throw "$($member.to): size or SHA-256 differs from trial-inputs.json" }
        }
    } finally {
        $archive.Dispose()
    }
}
Write-Output "Done: $root"
