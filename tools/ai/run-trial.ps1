<# Measures the trial models with the worker: each on the CPU, then on DirectML compared with the CPU outputs.
   -Trial is the folder fetch-trial-inputs.ps1 filled; -Exe is a built PhotoReviewAi.exe. Every run has a hard timeout;
   what this script started is stopped on every path, and leftovers are listed. #>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Trial,
    [Parameter(Mandatory = $true)][string]$Exe,
    [string[]]$Models,
    [int]$TimeoutSeconds = 180,
    [int]$Adapter = -1,
    [int]$Threads = 0,
    [switch]$CpuOnly,
    [switch]$Optimized
)
$ErrorActionPreference = 'Stop'
$manifest = Join-Path $PSScriptRoot 'trial-inputs.json'
$catalog = Get-Content -LiteralPath $manifest -Raw | ConvertFrom-Json
# `powershell -File` hands "-Models a,b" over as one string.
$wanted = @($Models | Where-Object { $_ } | ForEach-Object { $_ -split ',' })
$selected = @($catalog.models | Where-Object { $wanted.Count -eq 0 -or $wanted -contains $_.id })
if ($selected.Count -eq 0) { throw 'No model selected.' }
$Trial = (Resolve-Path -LiteralPath $Trial).ProviderPath
$Exe = (Resolve-Path -LiteralPath $Exe).ProviderPath

# The tag is in the path of everything this run starts, which is how leftovers are found.
$tag = 'ai-trial-' + [guid]::NewGuid().ToString('N')
$run = Join-Path (Join-Path $Trial 'runs') $tag
[void][IO.Directory]::CreateDirectory($run)

function Get-RunProcess {
    @(Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -like "*$tag*" -and $_.ProcessId -ne $PID })
}

function Invoke-Worker([string]$Label, [string[]]$Arguments) {
    $errorFile = Join-Path $run "$Label.stderr.txt"
    $line = ($Arguments | ForEach-Object { '"' + $_ + '"' }) -join ' '
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $process = Start-Process -FilePath $worker -ArgumentList $line -NoNewWindow -PassThru -RedirectStandardError $errorFile
    try {
        $null = $process.Handle # Keeps ExitCode readable.
        if ($process.WaitForExit($TimeoutSeconds * 1000)) {
            $exit = '0x{0:X8}' -f $process.ExitCode
        } else {
            $exit = 'TIMEOUT'
        }
    } finally {
        if (-not $process.HasExited) {
            & taskkill.exe /T /F /PID $process.Id | Out-Null
            $process.WaitForExit(10000) | Out-Null
        }
    }
    $log = Join-Path $run "$Label.log"
    $last = ''
    if (Test-Path -LiteralPath $log) { $last = [string](Get-Content -LiteralPath $log -Tail 1) }
    [pscustomobject]@{
        run = $Label; exit = $exit; seconds = [Math]::Round($watch.Elapsed.TotalSeconds, 1); last_step = $last
        error = [string](Get-Content -LiteralPath $errorFile -Tail 1)
    }
}

$oldTelemetry = $env:ORT_DISABLE_TELEMETRY
$watcher = $null
$results = @()
try {
    # A hard kill of this shell skips `finally`, so a second process waits for it and then stops what carries the tag.
    $guard = "Wait-Process -Id $PID -ErrorAction SilentlyContinue; " +
        "Get-CimInstance Win32_Process | Where-Object { `$_.CommandLine -like '*$tag*' -and `$_.ProcessId -ne `$PID } | " +
        "ForEach-Object { taskkill.exe /T /F /PID `$_.ProcessId }"
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($guard))
    $watcher = Start-Process -FilePath 'powershell.exe' -WindowStyle Hidden -PassThru `
        -ArgumentList '-NoProfile', '-NonInteractive', '-EncodedCommand', $encoded

    $env:ORT_DISABLE_TELEMETRY = '1'
    # The worker loads the runtime from its own folder only.
    $worker = Join-Path $run 'PhotoReviewAi.exe'
    Copy-Item -LiteralPath $Exe -Destination $worker
    foreach ($dll in 'onnxruntime.dll', 'DirectML.dll') {
        Copy-Item -LiteralPath (Join-Path (Join-Path $Trial 'runtime') $dll) -Destination (Join-Path $run $dll)
    }

    $results += Invoke-Worker 'adapters' @('adapters', '--out', (Join-Path $run 'adapters.json'))
    foreach ($model in $selected) {
        $id = $model.id
        $dump = Join-Path $run "$id-cpu.outputs"
        $common = @('measure', '--model', (Join-Path (Join-Path $Trial 'models') $model.file), '--manifest', $manifest, '--id', $id)
        if ($Threads -gt 0) { $common += @('--threads', "$Threads") }
        if ($Optimized) { $common += '--optimized' }
        $cpu = $common + @('--cpu', '--dump', $dump, '--out', (Join-Path $run "$id-cpu.json"), '--log', (Join-Path $run "$id-cpu.log"))
        $results += Invoke-Worker "$id-cpu" $cpu
        if ($CpuOnly) { continue }
        $gpu = $common + @('--out', (Join-Path $run "$id-dml.json"), '--log', (Join-Path $run "$id-dml.log"))
        if ($Adapter -ge 0) { $gpu += @('--adapter', "$Adapter") }
        if (Test-Path -LiteralPath $dump) { $gpu += @('--compare', $dump) }
        $results += Invoke-Worker "$id-dml" $gpu
    }
} finally {
    $env:ORT_DISABLE_TELEMETRY = $oldTelemetry
    foreach ($left in Get-RunProcess) {
        if (-not $watcher -or $left.ProcessId -ne $watcher.Id) { & taskkill.exe /T /F /PID $left.ProcessId | Out-Null }
    }
    if ($watcher -and -not $watcher.HasExited) { Stop-Process -Id $watcher.Id -Force -Confirm:$false }
    foreach ($copy in 'PhotoReviewAi.exe', 'onnxruntime.dll', 'DirectML.dll') {
        $path = Join-Path $run $copy
        if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path -Force -Confirm:$false -ErrorAction Continue }
    }
    $leftovers = @(Get-RunProcess)
    if ($leftovers.Count -gt 0) {
        Write-Warning ('Still running: ' + (($leftovers | ForEach-Object { "$($_.Name) $($_.ProcessId)" }) -join ', '))
    } else {
        Write-Output 'No leftover processes.'
    }
}
$results | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $run 'summary.json') -Encoding utf8
$results | Format-Table -AutoSize -Wrap
Write-Output "Results: $run"
