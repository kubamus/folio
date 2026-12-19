#requires -Version 7.0
<#
.SYNOPSIS
    Runs every packaging test with a hard time limit per test.

.DESCRIPTION
    Each test runs in its own process. If it exceeds -TimeoutSeconds the whole
    process tree is killed, so a hung test cannot stall a build.

    A test that cannot run on this machine (no bash, no OpenSSL 3, wrong OS) is
    reported as SKIPPED, and the script then exits with 2 unless -AllowSkips is
    given, so a skipped suite is never mistaken for a pass.

    Exit status: 0 all passed, 1 a test failed or timed out, 2 some tests skipped.
    FOLIO_TEST_BASH and FOLIO_TEST_PYTHON choose the interpreters explicitly.
#>
[CmdletBinding()]
param(
    [int] $TimeoutSeconds = 300,
    [switch] $AllowSkips
)

$ErrorActionPreference = 'Stop'
$testsDirectory = $PSScriptRoot
$repositoryRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$skipExitCode = 77

function Test-Runs([string] $Program, [string[]] $Arguments) {
    try {
        & $Program @Arguments *> $null
        return ($LASTEXITCODE -eq 0)
    } catch { return $false }
}

function Find-Bash {
    if ($env:FOLIO_TEST_BASH) { return $env:FOLIO_TEST_BASH }
    if ($IsWindows) {
        # System32\bash.exe is the WSL launcher and sees a different file system; use Git's bash.
        $gitCommand = Get-Command git.exe -ErrorAction SilentlyContinue
        $candidates = @("$env:ProgramFiles\Git\bin\bash.exe", "${env:ProgramFiles(x86)}\Git\bin\bash.exe")
        if ($gitCommand) { $candidates += Join-Path (Split-Path -Parent (Split-Path -Parent $gitCommand.Source)) 'bin\bash.exe' }
        return $candidates | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
    }
    return (Get-Command bash -ErrorAction SilentlyContinue)?.Source
}

function Find-Python {
    if ($env:FOLIO_TEST_PYTHON) { return $env:FOLIO_TEST_PYTHON }
    foreach ($name in 'python3', 'python') {
        $command = Get-Command $name -ErrorAction SilentlyContinue
        # The Microsoft Store "python" stub exists on PATH but cannot run scripts.
        if ($command -and (Test-Runs $command.Source @('-c', 'import sys; sys.exit(0)'))) { return $command.Source }
    }
    return $null
}

function Invoke-WithTimeout {
    param([string] $Program, [string[]] $Arguments, [int] $Seconds)
    $startInfo = [System.Diagnostics.ProcessStartInfo]::new($Program)
    foreach ($argument in $Arguments) { $startInfo.ArgumentList.Add($argument) }
    $startInfo.WorkingDirectory = $repositoryRoot
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    $startInfo.UseShellExecute = $false
    # A Windows PowerShell 5.1 child must not inherit PowerShell 7's module path,
    # or it cannot find its own built-in modules (Get-FileHash and others).
    $startInfo.Environment.Remove('PSModulePath') | Out-Null
    $process = [System.Diagnostics.Process]::Start($startInfo)
    # Read both streams concurrently so a chatty test cannot fill a pipe and deadlock.
    $standardOutput = $process.StandardOutput.ReadToEndAsync()
    $standardError = $process.StandardError.ReadToEndAsync()
    $timedOut = -not $process.WaitForExit($Seconds * 1000)
    if ($timedOut) { $process.Kill($true); $process.WaitForExit() }
    [pscustomobject] @{
        TimedOut = $timedOut
        ExitCode = if ($timedOut) { -1 } else { $process.ExitCode }
        Output   = $standardOutput.Result + $standardError.Result
    }
}

$bash = Find-Bash
$python = Find-Python
$windowsPowerShell = if ($IsWindows) { (Get-Command powershell.exe -ErrorAction SilentlyContinue)?.Source } else { $null }
$currentPowerShell = (Get-Process -Id $PID).Path

$suite = [System.Collections.Generic.List[object]]::new()
function Add-Test([string] $Name, [string] $Program, [string[]] $Arguments, [string] $MissingReason) {
    $suite.Add(@{ Name = $Name; Program = $Program; Arguments = $Arguments; MissingReason = $MissingReason })
}

foreach ($file in 'registration.tests.ps1', 'windows-packaging.tests.ps1') {
    $path = Join-Path $testsDirectory $file
    Add-Test "$file (PowerShell 7)" $currentPowerShell @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $path) $null
    Add-Test "$file (Windows PowerShell 5.1)" $windowsPowerShell @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $path) $(if (-not $windowsPowerShell) { 'powershell.exe not available' })
}
Add-Test 'macos.tests.sh' $bash @((Join-Path $testsDirectory 'macos.tests.sh')) $(if (-not $bash) { 'bash not found (set FOLIO_TEST_BASH)' })
Add-Test 'test_folio_update.py' $python @('-I', (Join-Path $testsDirectory 'test_folio_update.py')) $(if (-not $python) { 'python 3 not found (set FOLIO_TEST_PYTHON)' })

$results = foreach ($test in $suite) {
    if ($test.MissingReason) {
        [pscustomobject] @{ Name = $test.Name; Status = 'SKIPPED'; Detail = $test.MissingReason; Output = '' }
        continue
    }
    Write-Host "Running $($test.Name)..."
    $run = Invoke-WithTimeout -Program $test.Program -Arguments $test.Arguments -Seconds $TimeoutSeconds
    $status = if ($run.TimedOut) { 'TIMEOUT' } elseif ($run.ExitCode -eq 0) { 'PASSED' } elseif ($run.ExitCode -eq $skipExitCode) { 'SKIPPED' } else { 'FAILED' }
    $detail = switch ($status) {
        'TIMEOUT' { "killed after $TimeoutSeconds s" }
        'SKIPPED' { 'test reported it cannot run on this OS' }
        'FAILED' { "exit code $($run.ExitCode)" }
        default { '' }
    }
    [pscustomobject] @{ Name = $test.Name; Status = $status; Detail = $detail; Output = $run.Output }
}

Write-Host ''
foreach ($result in $results) {
    if ($result.Status -in 'FAILED', 'TIMEOUT') { Write-Host "---- $($result.Name) output ----"; Write-Host $result.Output }
    Write-Host ("{0,-8} {1}  {2}" -f $result.Status, $result.Name, $result.Detail)
}

$failed = @($results | Where-Object { $_.Status -in 'FAILED', 'TIMEOUT' }).Count
$skipped = @($results | Where-Object { $_.Status -eq 'SKIPPED' }).Count
Write-Host ''
Write-Host "Packaging tests: $(@($results | Where-Object Status -eq 'PASSED').Count) passed, $failed failed, $skipped skipped"
if ($failed -gt 0) { exit 1 }
if ($skipped -gt 0 -and -not $AllowSkips) { Write-Host 'Some tests were skipped; pass -AllowSkips only if that is expected.'; exit 2 }
exit 0
