<# W10-R4: pinned packages only, no C# checkout on runners, no committed DLLs.
   -Verify is read-only/offline. PackageDirectory allows an offline cache, never bypasses pins. #>
[CmdletBinding()]
param([switch]$Verify, [string]$PackageDirectory)
. (Join-Path $PSScriptRoot 'release-common.ps1')
$root = Split-Path $PSScriptRoot
if (-not $PackageDirectory) { $PackageDirectory = Join-Path $root 'target\release-inputs' }
$specs = @(
    @{ Name='libraw'; Package='LibRaw-0.22.2-Win64.zip'; Url='https://www.libraw.org/data/LibRaw-0.22.2-Win64.zip'; Dll='LibRaw-0.22.2/bin/libraw.dll'; Target='libraw.dll' },
    # cargo-deny only audits crates: nothing tracks advisories for these native DLLs. Review the libjpeg-turbo (and LibRaw) security
    # notes before a release and move the pin with its hashes if needed (SECURITY-REVIEW-2026-12-03, media-4).
    @{ Name='turbojpeg'; Package='libjpeg-turbo-native-windows.3.0.0.nupkg'; Url='https://www.nuget.org/api/v2/package/libjpeg-turbo-native-windows/3.0.0'; Dll='lib/net6.0/Turbojpeg.dll'; Target='turbojpeg.dll' },
    # The runtime of the AI worker. Its version must match the `ort` crate (api-24 in Cargo.toml).
    @{ Name='onnxruntime'; Package='microsoft.ml.onnxruntime.directml.1.24.4.nupkg'; Url='https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime.directml/1.24.4/microsoft.ml.onnxruntime.directml.1.24.4.nupkg'; Dll='runtimes/win-x64/native/onnxruntime.dll'; Target='onnxruntime.dll' },
    @{ Name='directml'; Package='microsoft.ai.directml.1.15.4.nupkg'; Url='https://api.nuget.org/v3-flatcontainer/microsoft.ai.directml/1.15.4/microsoft.ai.directml.1.15.4.nupkg'; Dll='bin/x64-win/DirectML.dll'; Target='DirectML.dll' }
)
$licenceFolder = Join-Path $root 'target\release-inputs\ai-licences'
# Validate every pin BEFORE network, extraction or staging. A missing TurboJPEG package pin blocks release.
foreach ($spec in $specs) {
    $spec.PackagePin = Read-ReleasePin (Join-Path $root "native\$($spec.Name).package.sha256")
    $spec.DllPin = Read-ReleasePin (Join-Path $root "native\$($spec.Name).sha256")
}
if ($Verify) {
    foreach ($spec in $specs) {
        Assert-ReleaseHash (Join-Path $PackageDirectory $spec.Package) $spec.PackagePin
        Assert-ReleaseHash (Join-Path $root "native\x64\$($spec.Target)") $spec.DllPin
        foreach ($name in (Get-ReleaseAiLicences $spec.Name).Keys) {
            if (-not (Test-Path -LiteralPath (Join-Path $licenceFolder $name) -PathType Leaf)) { throw "Missing release file: $name" }
        }
    }
    Write-Output 'PASS: pinned native packages and DLLs (offline, read-only)'
    return
}
[void][IO.Directory]::CreateDirectory($PackageDirectory)
$scratch = Join-Path $PackageDirectory ('extract-' + [guid]::NewGuid().ToString('N'))
try {
    foreach ($spec in $specs) {
        $package = Join-Path $PackageDirectory $spec.Package
        if (-not (Test-Path -LiteralPath $package -PathType Leaf)) {
            # Bounded transport; HTTPS for the original request AND every redirect.
            & curl.exe --fail --location --proto '=https' --proto-redir '=https' --connect-timeout 20 --max-time 600 $spec.Url -o "$package.download"
            if ($LASTEXITCODE -ne 0) { throw "Native download failed: $($spec.Name)" }
            Assert-ReleaseHash "$package.download" $spec.PackagePin
            Move-Item -LiteralPath "$package.download" -Destination $package
        }
        Assert-ReleaseHash $package $spec.PackagePin
        $extract = Join-Path $scratch $spec.Name
        Expand-ReleaseArchive $package $extract
        Assert-ReleaseHash (Join-Path $extract $spec.Dll) $spec.DllPin
    }
    # Every package and DLL verified before staging any of them.
    $dest = Join-Path $root 'native\x64'
    [void][IO.Directory]::CreateDirectory($dest)
    [void][IO.Directory]::CreateDirectory($licenceFolder)
    foreach ($spec in $specs) {
        $extract = Join-Path $scratch $spec.Name
        $target = Join-Path $dest $spec.Target
        Copy-Item -LiteralPath (Join-Path $extract $spec.Dll) -Destination $target -Force
        Assert-ReleaseHash $target $spec.DllPin
        $licences = Get-ReleaseAiLicences $spec.Name
        foreach ($name in $licences.Keys) {
            Copy-Item -LiteralPath (Join-Path $extract $licences[$name]) -Destination (Join-Path $licenceFolder $name) -Force
        }
    }
    Write-Output 'PASS: fetched and staged the pinned native DLLs and runtime licences'
} finally { Remove-ReleaseScratch $scratch $PackageDirectory }
