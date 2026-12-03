# Static check of ci.yml: the nightly schedule must really run the dependency advisory audit, and nothing else.
$ErrorActionPreference = 'Stop'
$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../..'))
$workflow = [IO.File]::ReadAllText((Join-Path $repo '.github/workflows/ci.yml')).Replace("`r`n", "`n")

function Get-ScheduleProblem([string]$Text) {
    if ($Text -notmatch '(?m)^  schedule:\n    - cron:') { return 'no schedule trigger' }
    $jobs = $Text.Substring($Text.IndexOf("`njobs:`n"))
    $blocks = [regex]::Matches($jobs, '(?ms)^  (?<name>[A-Za-z0-9_-]+):\n(?<body>.*?)(?=^  [A-Za-z0-9_-]+:\n|\z)')
    $job = @($blocks | Where-Object { $_.Groups['name'].Value -eq 'repo-checks' })
    if ($job.Count -ne 1) { return 'no repo-checks job' }
    $job = $job[0].Groups['body'].Value
    if ($job -match '(?m)^    (if|needs):') { return 'repo-checks is skipped on schedule' }
    $steps = @([regex]::Split($job, '(?m)^      - ') | Select-Object -Skip 1)
    $audit = @($steps | Where-Object { $_ -match 'cargo deny --locked check .*\badvisories\b' })
    if ($audit.Count -ne 1 -or $audit[0] -match 'schedule') { return 'advisory audit step missing or excluded from schedule' }
    if (-not $job.Contains('$runAudit = $env:GITHUB_EVENT_NAME -ne ''pull_request''')) { return 'schedule does not turn the audit on' }
    foreach ($name in @('Check synced assets', 'Release tooling selftests')) {
        $step = @($steps | Where-Object { $_.StartsWith("name: $name") })
        if ($step.Count -ne 1 -or $step[0] -notmatch "(?m)^        if: github\.event_name != 'schedule'$") { return "step '$name' must not run on schedule" }
    }
    # Every other job stays out of the nightly run, directly or through `needs: changes`.
    foreach ($block in $blocks) {
        $name = $block.Groups['name'].Value
        if ($name -eq 'repo-checks') { continue }
        $body = $block.Groups['body'].Value
        $excluded = $body -match "(?m)^    if: .*github\.event_name != 'schedule'"
        $viaChanges = $body -match '(?m)^    needs: changes$' -and $body -match "(?m)^    if: .*needs\.changes\.outputs\.rust == 'true'"
        if (-not $excluded -and -not $viaChanges) { return "job '$name' would run on schedule" }
    }
    if ($Text -notmatch "(?m)^  group: .*github\.event_name == 'schedule'") { return 'schedule shares the concurrency group of master pushes' }
    return ''
}

$problem = Get-ScheduleProblem $workflow
if ($problem) { throw "FAIL ci.yml: $problem" }
Write-Output 'ok nightly schedule runs the advisory audit only'
foreach ($case in @(
    @{ Name='skipped job'; Text=$workflow.Replace("  repo-checks:`n", "  repo-checks:`n    if: github.event_name != 'schedule'`n"); Error='repo-checks is skipped' },
    @{ Name='no audit'; Text=$workflow.Replace('check --config deny.toml advisories', 'check --config deny.toml'); Error='advisory audit step' },
    @{ Name='extra job'; Text=($workflow.TrimEnd() + "`n  extra:`n    runs-on: ubuntu-latest`n"); Error='would run on schedule' }
)) {
    $problem = Get-ScheduleProblem $case.Text
    if ($problem -notmatch $case.Error) { throw "FAIL $($case.Name): $problem" }
    Write-Output "ok rejects $($case.Name)"
}
Write-Output 'ci workflow selftest PASSED (real workflow + 3 rejection cases)'
exit 0
