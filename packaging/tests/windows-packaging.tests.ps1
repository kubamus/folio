# Tests for sign-windows.ps1, build-windows.ps1 and folio.iss.
#
# signtool, Inno Setup and cargo are replaced by recording fakes, so these tests
# need no certificate, SDK or network and sign nothing. They check the commands
# that would be run, their order, and that secrets are not echoed.
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

if ($env:OS -ne 'Windows_NT') {
    Write-Host 'SKIP windows packaging tests: Windows only'
    exit 77
}

$windowsDirectory = Join-Path (Split-Path -Parent $PSScriptRoot) 'windows'
$signScript = Join-Path $windowsDirectory 'sign-windows.ps1'
$buildScript = Join-Path $windowsDirectory 'build-windows.ps1'
$failures = [System.Collections.Generic.List[string]]::new()
$passed = 0
$workDirectory = Join-Path ([System.IO.Path]::GetTempPath()) ("folio-windows-packaging-tests-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $workDirectory | Out-Null
$logPath = Join-Path $workDirectory 'calls.log'

$managedVariables = 'FOLIO_SIGN_CERT_THUMBPRINT', 'FOLIO_SIGN_PFX_PATH', 'FOLIO_SIGN_PFX_PASSWORD', 'FOLIO_SIGN_DLIB_PATH',
'FOLIO_SIGN_DLIB_METADATA', 'FOLIO_SIGN_TIMESTAMP_URL', 'FOLIO_SIGNTOOL', 'FOLIO_ISCC', 'FOLIO_FAKE_LOG', 'FOLIO_FAKE_VERIFY_FAILS', 'FOLIO_FAKE_ISCC_FAILS'
$savedEnvironment = @{}
foreach ($name in $managedVariables) { $savedEnvironment[$name] = [Environment]::GetEnvironmentVariable($name) }

function Reset-Environment {
    foreach ($name in $managedVariables) { [Environment]::SetEnvironmentVariable($name, $null) }
    if (Test-Path $logPath) { Remove-Item $logPath }
    $env:FOLIO_FAKE_LOG = $logPath
}

function Test-Case {
    param([string] $Name, [scriptblock] $Body)
    Reset-Environment
    try {
        & $Body
        $script:passed++
        Write-Host "  ok   $Name"
    } catch {
        $script:failures.Add("$Name : $($_.Exception.Message)")
        Write-Host "  FAIL $Name : $($_.Exception.Message)"
    }
}
function Assert-True($Condition, $Message) { if (-not $Condition) { throw "Assertion failed: $Message" } }
function Assert-Throws([scriptblock] $Body, [string] $Pattern) {
    $thrown = $null
    try { & $Body } catch { $thrown = $_.Exception.Message }
    if ($null -eq $thrown) { throw "Expected an error matching '$Pattern' but nothing was thrown" }
    if ($thrown -notmatch $Pattern) { throw "Error '$thrown' does not match '$Pattern'" }
}
function Get-Log {
    $lines = @()
    if (Test-Path $logPath) { $lines = @(Get-Content -LiteralPath $logPath) }
    return , $lines
}

# Fake signtool: logs its arguments; `verify` fails when FOLIO_FAKE_VERIFY_FAILS is set.
$fakeSigntool = Join-Path $workDirectory 'fake-signtool.ps1'
Set-Content -LiteralPath $fakeSigntool -Value @'
Add-Content -LiteralPath $env:FOLIO_FAKE_LOG -Value ("signtool " + ($args -join ' '))
if ($args[0] -eq 'verify' -and $env:FOLIO_FAKE_VERIFY_FAILS) { exit 1 }
exit 0
'@
# Fake Inno Setup compiler: logs its arguments and produces the installer file.
$fakeIscc = Join-Path $workDirectory 'fake-iscc.ps1'
Set-Content -LiteralPath $fakeIscc -Value @'
Add-Content -LiteralPath $env:FOLIO_FAKE_LOG -Value ("iscc " + ($args -join ' '))
if ($env:FOLIO_FAKE_ISCC_FAILS) { exit 2 }
$version = ($args | Where-Object { $_ -like '/DAppVersion=*' }) -replace '^/DAppVersion=', ''
$output = ($args | Where-Object { $_ -like '/DOutputDirectory=*' }) -replace '^/DOutputDirectory=', ''
Set-Content -LiteralPath (Join-Path $output "Folio-$version-windows-x86_64-setup.exe") -Value 'fake installer'
exit 0
'@
$fakeBinary = Join-Path $workDirectory 'folio.exe'
Set-Content -LiteralPath $fakeBinary -Value 'fake folio binary'
$thumbprint = 'A' * 40
$secret = 'S3cr3t-Passw0rd-do-not-print'

function New-OutputDirectory { Join-Path $workDirectory ('out-' + [guid]::NewGuid().ToString('N')) }

try {
    Write-Host 'sign-windows.ps1'
    Test-Case 'signs with SHA-256, a timestamp and verifies afterwards' {
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        $env:FOLIO_SIGN_CERT_THUMBPRINT = $thumbprint
        & $signScript -Path $fakeBinary 6>&1 | Out-Null
        $log = Get-Log
        Assert-True ($log.Count -eq 2) "expected sign + verify, got $($log.Count) calls"
        Assert-True ($log[0] -match '^signtool sign /fd SHA256 /td SHA256 /tr http://timestamp\.digicert\.com /d Folio /sha1 A{40} ') "sign command: $($log[0])"
        Assert-True ($log[1] -match '^signtool verify /pa ') "verify command: $($log[1])"
    }
    Test-Case 'a custom timestamp server and machine store are honoured' {
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        & $signScript -Path $fakeBinary -CertificateThumbprint $thumbprint -UseMachineStore -TimestampUrl 'https://timestamp.example/tsa' 6>&1 | Out-Null
        Assert-True ((Get-Log)[0] -match '/tr https://timestamp\.example/tsa .* /sha1 A{40} /sm ') 'timestamp or /sm missing'
    }
    Test-Case 'dlib signing passes the dlib and metadata' {
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        & $signScript -Path $fakeBinary -DlibPath 'C:\dlib\x.dll' -DlibMetadataPath 'C:\dlib\meta.json' 6>&1 | Out-Null
        Assert-True ((Get-Log)[0] -match '/dlib C:\\dlib\\x\.dll /dmdf C:\\dlib\\meta\.json') 'dlib arguments missing'
    }
    Test-Case 'no signing method is refused without calling signtool' {
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        Assert-Throws { & $signScript -Path $fakeBinary } 'exactly one signing method'
        Assert-True ((Get-Log).Count -eq 0) 'signtool must not run'
    }
    Test-Case 'two signing methods are refused' {
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        Assert-Throws { & $signScript -Path $fakeBinary -CertificateThumbprint $thumbprint -DlibPath 'x' -DlibMetadataPath 'y' } 'exactly one signing method'
    }
    Test-Case 'a malformed thumbprint is refused' {
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        Assert-Throws { & $signScript -Path $fakeBinary -CertificateThumbprint 'not-a-thumbprint' } '40 hexadecimal'
    }
    Test-Case 'PFX signing needs the password in the environment, never in a parameter' {
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        Assert-True (-not ((Get-Command $signScript).Parameters.Keys -match 'Password')) 'script must not take a password parameter'
        Assert-Throws { & $signScript -Path $fakeBinary -PfxPath $fakeBinary } 'FOLIO_SIGN_PFX_PASSWORD'
    }
    Test-Case 'the PFX password is never printed' {
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        $env:FOLIO_SIGN_PFX_PASSWORD = $secret
        $output = & $signScript -Path $fakeBinary -PfxPath $fakeBinary 6>&1 *>&1 | Out-String
        Assert-True ($output -notmatch [regex]::Escape($secret)) 'password leaked into script output'
        Assert-True ($output -match '/p \*{8}') 'password should be masked'
        $dryRun = & $signScript -Path $fakeBinary -PfxPath $fakeBinary -DryRun *>&1 | Out-String
        Assert-True ($dryRun -notmatch [regex]::Escape($secret)) 'password leaked in dry run'
    }
    Test-Case 'a failed verification fails the script' {
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        $env:FOLIO_FAKE_VERIFY_FAILS = '1'
        Assert-Throws { & $signScript -Path $fakeBinary -CertificateThumbprint $thumbprint 6>&1 | Out-Null } 'signtool failed'
    }
    Test-Case '-VerifyOnly never signs' {
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        & $signScript -Path $fakeBinary -VerifyOnly 6>&1 | Out-Null
        $log = Get-Log
        Assert-True ($log.Count -eq 1 -and $log[0] -match '^signtool verify') 'only verify expected'
    }
    Test-Case '-DryRun runs nothing and accepts files that do not exist yet' {
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        & $signScript -Path (Join-Path $workDirectory 'missing.exe') -CertificateThumbprint $thumbprint -DryRun 6>&1 | Out-Null
        Assert-True ((Get-Log).Count -eq 0) 'nothing should run'
    }
    Test-Case 'a missing file is refused' {
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        Assert-Throws { & $signScript -Path (Join-Path $workDirectory 'missing.exe') -CertificateThumbprint $thumbprint } 'File not found'
    }

    Write-Host 'build-windows.ps1'
    Test-Case 'an unsigned build produces clearly marked, verifiable packages' {
        $out = New-OutputDirectory
        & $buildScript -Version 1.2.3 -BinaryPath $fakeBinary -OutputDirectory $out -Unsigned -SkipInstaller 3>&1 6>&1 | Out-Null
        $zip = Join-Path $out 'Folio-1.2.3-windows-x86_64-UNSIGNED.zip'
        Assert-True (Test-Path $zip) 'zip missing or not marked UNSIGNED'
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $archive = [System.IO.Compression.ZipFile]::OpenRead($zip)
        try { $entries = @($archive.Entries | ForEach-Object { $_.FullName -replace '\\', '/' }) } finally { $archive.Dispose() }
        foreach ($expected in 'folio.exe', 'LICENSE', 'integration/register-folio.ps1', 'integration/FolioRegistration.ps1') {
            Assert-True ($entries -contains $expected) "zip lacks $expected (has: $($entries -join ', '))"
        }
        $sums = Get-Content (Join-Path $out 'SHA256SUMS-UNSIGNED.txt')
        $actual = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
        Assert-True ($sums -contains "$actual  Folio-1.2.3-windows-x86_64-UNSIGNED.zip") 'checksum line missing or wrong'
        Assert-True ((Get-Log).Count -eq 0) 'an unsigned build must not call signtool'
    }
    Test-Case 'a release build without signing configuration stops before building' {
        $out = New-OutputDirectory
        Assert-Throws { & $buildScript -Version 1.2.3 -OutputDirectory $out -SkipInstaller } 'exactly one signing method'
        Assert-True (-not (Test-Path (Join-Path $out '*.zip'))) 'no package may exist'
    }
    Test-Case 'a release build signs binaries and scripts, builds and verifies the installer' {
        $out = New-OutputDirectory
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        $env:FOLIO_SIGN_CERT_THUMBPRINT = $thumbprint
        $env:FOLIO_ISCC = $fakeIscc
        & $buildScript -Version 1.2.3 -BinaryPath $fakeBinary -OutputDirectory $out 3>&1 6>&1 | Out-Null
        $log = Get-Log
        $signed = @($log | Where-Object { $_ -match '^signtool sign ' })
        Assert-True ($signed.Count -eq 3) "expected 3 signed files before packaging, got $($signed.Count)"
        foreach ($name in 'folio.exe', 'register-folio.ps1', 'FolioRegistration.ps1') {
            Assert-True (@($signed | Where-Object { $_.EndsWith($name) }).Count -eq 1) "$name was not signed"
        }
        $isccIndex = [array]::FindIndex($log, [Predicate[string]] { param($line) $line.StartsWith('iscc ') })
        $lastSignIndex = [array]::FindLastIndex($log, [Predicate[string]] { param($line) $line.StartsWith('signtool sign ') })
        Assert-True ($isccIndex -gt $lastSignIndex) 'files must be signed before the installer is compiled'
        $iscc = $log[$isccIndex]
        Assert-True ($iscc -match '/DSignedBuild=1') 'installer signing not enabled'
        Assert-True ($iscc -match '/Sfoliosign=powershell\.exe .*sign-windows\.ps1\$q -Path \$f') 'sign tool definition missing'
        Assert-True ($log[-1] -match '^signtool verify /pa .*setup\.exe$') 'installer signature was not verified last'
        $sums = Get-Content (Join-Path $out 'SHA256SUMS.txt')
        Assert-True ($sums.Count -eq 2 -and ($sums -match 'setup\.exe$')) 'checksums must cover zip and installer'
        Assert-True (-not (Test-Path (Join-Path $out '*UNSIGNED*'))) 'a signed build must not carry the UNSIGNED mark'
    }
    Test-Case 'a failing installer compiler aborts the build without writing checksums' {
        $out = New-OutputDirectory
        $env:FOLIO_SIGNTOOL = $fakeSigntool
        $env:FOLIO_SIGN_CERT_THUMBPRINT = $thumbprint
        $env:FOLIO_ISCC = $fakeIscc
        $env:FOLIO_FAKE_ISCC_FAILS = '1'
        Assert-Throws { & $buildScript -Version 1.2.3 -BinaryPath $fakeBinary -OutputDirectory $out 3>&1 6>&1 | Out-Null } 'failed with exit code 2'
        Assert-True (-not (Test-Path (Join-Path $out 'SHA256SUMS.txt'))) 'no checksum file for a failed build'
    }
    Test-Case 'invalid versions are rejected' {
        Assert-Throws { & $buildScript -Version '1.2' -BinaryPath $fakeBinary -OutputDirectory (New-OutputDirectory) -Unsigned } 'Version must look like'
    }

    Write-Host 'folio.iss (static checks; the script itself is compiled only with Inno Setup)'
    $installerScript = Get-Content -LiteralPath (Join-Path $windowsDirectory 'folio.iss') -Raw
    Test-Case 'the installer is per-user and needs no administrator rights' {
        Assert-True ($installerScript -match '(?m)^PrivilegesRequired=lowest') 'PrivilegesRequired=lowest missing'
        Assert-True ($installerScript -notmatch 'HKLM|HKEY_LOCAL_MACHINE|commonpf|PrivilegesRequiredOverridesAllowed') 'machine-wide settings found'
    }
    Test-Case 'the uninstaller removes shell integration and shell options are opt-in' {
        Assert-True ($installerScript -match '(?s)\[UninstallRun\].*-Action Unregister') 'uninstall does not unregister'
        foreach ($task in 'folderactions', 'folderactions\\defaultfolder', 'folderactions\\filereveal') {
            Assert-True ($installerScript -match "Name: `"$task`".*Flags: unchecked") "$task must default to off"
        }
    }
    Test-Case 'the installer AppId is stable and unique' {
        Assert-True ($installerScript -match '(?m)^AppId=\{\{4390B282-6B62-42B4-A0C7-375C097E2FA9\}') 'AppId changed: this breaks upgrades and uninstalls'
    }
} finally {
    foreach ($name in $managedVariables) { [Environment]::SetEnvironmentVariable($name, $savedEnvironment[$name]) }
    Remove-Item -LiteralPath $workDirectory -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ''
Write-Host "windows packaging tests: $passed passed, $($failures.Count) failed"
if ($failures.Count -gt 0) { $failures | ForEach-Object { Write-Host "  $_" }; exit 1 }
exit 0
