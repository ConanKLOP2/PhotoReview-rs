$ErrorActionPreference = 'Stop'
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../..'))
. (Join-Path $repo 'tools/release-common.ps1')
$scratch = Join-Path ([IO.Path]::GetTempPath()) ('release-workflow-' + [guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($scratch)
try {
    $path = Join-Path $scratch 'release.yml'
    $workflow = [IO.File]::ReadAllText((Join-Path $repo '.github/workflows/release.yml'))
    foreach ($case in @(
        @{ Name='secret'; Text=$workflow.Replace('github.token','secrets.TOKEN'); Error='secrets' },
        @{ Name='action pin'; Text=$workflow.Replace('3d3c42e5aac5ba805825da76410c181273ba90b1','v7'); Error='Unpinned' },
        @{ Name='PR trigger'; Text=$workflow.Replace('  workflow_dispatch:',"  pull_request:`n  workflow_dispatch:"); Error='manual dispatch' },
        @{ Name='smoke gate'; Text=$workflow.Replace('continue-on-error: false','continue-on-error: true'); Error='Missing release gate' },
        @{ Name='no AI worker build'; Text=$workflow.Replace('-p pr-ai-worker','-p pr-shell'); Error='Missing release gate' },
        @{ Name='no AI worker import check'; Text=$workflow.Replace('-- exe_imports','-- serve'); Error='Missing release gate' },
        @{ Name='no AI runtime smoke'; Text=$workflow.Replace("'PhotoReviewAi.exe') -ArgumentList 'check'","'PhotoReviewAi.exe') -ArgumentList 'adapters'"); Error='Missing release gate' },
        @{ Name='no MCP server build'; Text=$workflow.Replace('cargo build --release --locked -p pr-mcp','cargo build --release --locked -p pr-shell'); Error='Missing release gate' },
        @{ Name='no MCP server import check'; Text=$workflow.Replace('-p pr-mcp --locked --test exe_imports','-p pr-mcp --locked --test protocol'); Error='Missing release gate' },
        @{ Name='no MCP server smoke'; Text=$workflow.Replace('Smoke MCP server','MCP server'); Error='Missing release gate' },
        @{ Name='no MCP server runtime smoke'; Text=$workflow.Replace("'PhotoReviewMcp.exe') -ArgumentList 'check'","'PhotoReviewMcp.exe') -ArgumentList 'serve'"); Error='Missing release gate' },
        @{ Name='no native decoder tests'; Text=$workflow.Replace('-- --include-ignored','--'); Error='Missing release gate' },
        @{ Name='persisted credentials'; Text=$workflow.Replace('persist-credentials: false','persist-credentials: true'); Error='persist-credentials' },
        @{ Name='writing build job'; Text=$workflow.Replace('      checks: read',"      checks: read`n      packages: write"); Error='Only the publish job' },
        @{ Name='checkout in publish'; Text=$workflow.Replace('actions/download-artifact@','actions/checkout@'); Error='persist-credentials|only download' },
        @{ Name='script in publish'; Text=($workflow.TrimEnd() + "`n          ./tools/pack-release.ps1`n"); Error='only download' }
    )) {
        [IO.File]::WriteAllText($path,$case.Text,[Text.UTF8Encoding]::new($false))
        $failure = ''
        try { & (Join-Path $repo 'tools/check-release-workflow.ps1') -Path $path | Out-Null } catch { $failure=$_.Exception.Message }
        if ($failure -notmatch $case.Error) { throw "FAIL $($case.Name): $failure" }
        Write-Output "ok rejects $($case.Name)"
    }
    & (Join-Path $repo 'tools/check-release-workflow.ps1')

    # Run the exact inline preflight script against a fake gh: which build-test check runs let a commit be released.
    $lf = $workflow.Replace("`r`n", "`n")
    $marker = "        run: |`n"
    $from = $lf.IndexOf($marker, $lf.IndexOf('      - name: Validate tag, CI, and absence of release')) + $marker.Length
    $to = $lf.IndexOf('      - name: Checkout tagged commit', $from)
    $preflight = [scriptblock]::Create(($lf.Substring($from, $to - $from) -replace '(?m)^          ', ''))
    $savedOutput = $env:GITHUB_OUTPUT
    $checkCases = @(
        @{ Name='success followed by a nightly skip'; Accept=$true; Runs=@("10`tbuild-test`tcompleted`tsuccess", "11`tbuild-test`tcompleted`tskipped") },
        @{ Name='success followed by several nightly skips'; Accept=$true; Runs=@("12`tbuild-test`tcompleted`tskipped", "10`tbuild-test`tcompleted`tsuccess", "11`tbuild-test`tcompleted`tskipped") },
        @{ Name='failure followed by a nightly skip'; Accept=$false; Runs=@("10`tbuild-test`tcompleted`tfailure", "11`tbuild-test`tcompleted`tskipped") },
        @{ Name='newer failure behind an old success and a skip'; Accept=$false; Runs=@("10`tbuild-test`tcompleted`tsuccess", "11`tbuild-test`tcompleted`tfailure", "12`tbuild-test`tcompleted`tskipped") },
        @{ Name='cancelled run followed by a skip'; Accept=$false; Runs=@("10`tbuild-test`tcompleted`tsuccess", "11`tbuild-test`tcompleted`tcancelled", "12`tbuild-test`tcompleted`tskipped") },
        @{ Name='pending run followed by a skip'; Accept=$false; Runs=@("10`tbuild-test`tcompleted`tsuccess", "11`tbuild-test`tqueued`t", "12`tbuild-test`tcompleted`tskipped") },
        @{ Name='only skipped runs'; Accept=$false; Runs=@("10`tbuild-test`tcompleted`tskipped", "11`tbuild-test`tcompleted`tskipped") },
        @{ Name='no build-test run'; Accept=$false; Runs=@("10`trepo-checks`tcompleted`tsuccess") }
    )
    try {
        & {
            function gh {
                $global:LASTEXITCODE = 0
                $call = $args -join ' '
                if ($call -match '/git/ref/tags/') { return 'refs/tags/v1.2.3' }
                if ($call -match '/check-runs\?') { return $script:runs }
                if ($call -match '/commits/') { return ('a' * 40) }
                if ($call -match '/releases\?') { return @() }
                throw "Unexpected gh call: $call"
            }
            $env:TAG='v1.2.3'; $env:RUN_SMOKE='true'; $env:SMOKE_RESULT=''; $env:GITHUB_REPOSITORY='fixture/repository'
            $env:GITHUB_OUTPUT = Join-Path $scratch 'preflight-output'
            foreach ($case in $checkCases) {
                $script:runs = $case.Runs
                [IO.File]::WriteAllText($env:GITHUB_OUTPUT, '')
                $failure = ''
                try { & $preflight } catch { $failure=$_.Exception.Message }
                $accepted = [bool]((Get-Content -LiteralPath $env:GITHUB_OUTPUT -Raw) -match ('sha=' + ('a' * 40)))
                if ($case.Accept) {
                    if ($failure -or -not $accepted) { throw "FAIL preflight $($case.Name): $failure" }
                    Write-Output "ok preflight accepts $($case.Name)"
                } else {
                    if ($failure -notmatch 'not green' -or $accepted) { throw "FAIL preflight $($case.Name): $failure" }
                    Write-Output "ok preflight rejects $($case.Name)"
                }
            }
        }
    } finally { $env:GITHUB_OUTPUT = $savedOutput }

    # Run the exact inline publish script against a fake gh in the scratch folder; no GitHub request occurs.
    $step = $lf.Substring($lf.IndexOf('      - name: Create GitHub release'))
    $publish = [scriptblock]::Create(($step.Substring($step.IndexOf($marker) + $marker.Length) -replace '(?m)^          ', ''))
    function gh {
        $global:LASTEXITCODE = 0
        $call = $args -join ' '
        if ($call -match '/commits/') { return $script:sha }
        if ($call -match 'generate-notes') { return 'generated changes' }
        if ($call -match '/releases\?') { return $script:releaseTags }
        if ($call -match '^release create ') { $script:created = $call; return }
        throw "Unexpected gh call: $call"
    }
    $env:TAG='v1.2.3'; $env:EXPECTED_SHA='a' * 40; $env:GITHUB_REPOSITORY='fixture/repository'
    [IO.File]::WriteAllText((Join-Path $scratch 'release-notes-head.md'), 'notice', [Text.UTF8Encoding]::new($false))
    Push-Location $scratch
    try {
        foreach ($case in @(
            @{ Name='moved tag'; Sha=('b' * 40); Tags=@(); Error='no longer points' },
            @{ Name='existing release'; Sha=('a' * 40); Tags=@('v1.2.3'); Error='already exists' }
        )) {
            $script:sha=$case.Sha; $script:releaseTags=$case.Tags; $script:created=''
            $failure = ''
            try { & $publish } catch { $failure=$_.Exception.Message }
            if ($failure -notmatch $case.Error -or $script:created) { throw "FAIL publish $($case.Name): $failure" }
            Write-Output "ok publish rejects $($case.Name)"
        }
        $script:sha='a' * 40; $script:releaseTags=@('v1.2.2'); $script:created=''
        & $publish
        if ($script:created -notmatch '\Arelease create v1\.2\.3 PhotoReviewRs-v1\.2\.3-win-x64\.zip SHA256SUMS .*--verify-tag') { throw "FAIL publish create: $($script:created)" }
        if ([IO.File]::ReadAllText((Join-Path $scratch 'release-notes.md')) -cne "notice`n`ngenerated changes") { throw 'FAIL publish notes' }
        Write-Output 'ok publish creates the release from the downloaded assets'
    } finally { Pop-Location }
    Write-Output 'release workflow selftest PASSED (16 rejection cases, real workflow, 8 preflight check-run cases, 3 publish cases)'
} finally { Remove-ReleaseScratch $scratch ([IO.Path]::GetTempPath()) }
# Explicit success code: child processes started by the rejection cases leave a non-zero $LASTEXITCODE behind, which the CI step would otherwise report as a failure.
exit 0
