<#
.SYNOPSIS
    Builds, signs and packages Folio for Windows.

.DESCRIPTION
    1. cargo build --locked --release -p folio (or use -BinaryPath)
    2. stages folio.exe, LICENSE and the registration scripts
    3. signs the executable and scripts (see sign-windows.ps1)
    4. creates a portable zip, and an installer when Inno Setup (iscc) is found
    5. verifies the signatures and writes SHA256SUMS.txt

    A release build must be signed: without signing configuration the script
    stops. Pass -Unsigned to build local test packages, whose file names carry
    "-UNSIGNED" so they are never mistaken for a release.

    Signing is configured with FOLIO_SIGN_* variables, see sign-windows.ps1.
    FOLIO_ISCC overrides the location of Inno Setup's iscc.exe.
    Output goes to target\packaging\windows (ignored by Git).
#>
[CmdletBinding()]
param(
    # Defaults to the version in the workspace Cargo.toml.
    [string] $Version,
    [string] $BinaryPath,
    [string] $OutputDirectory,
    [switch] $Unsigned,
    [switch] $SkipInstaller
)

$ErrorActionPreference = 'Stop'
$repositoryRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
if (-not $OutputDirectory) { $OutputDirectory = Join-Path $repositoryRoot 'target\packaging\windows' }
$signScript = Join-Path $PSScriptRoot 'sign-windows.ps1'

function Get-WorkspaceVersion {
    $cargoToml = Get-Content -LiteralPath (Join-Path $repositoryRoot 'Cargo.toml') -Raw
    if ($cargoToml -notmatch '(?ms)\[workspace\.package\].*?^version\s*=\s*"([^"]+)"') { throw 'Could not read the version from Cargo.toml.' }
    return $Matches[1]
}

function Invoke-Checked([string] $Tool, [string[]] $Arguments) {
    Write-Host "$Tool $($Arguments -join ' ')"
    & $Tool @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Tool failed with exit code $LASTEXITCODE" }
}

function Find-Iscc {
    if ($env:FOLIO_ISCC) { return $env:FOLIO_ISCC }
    $onPath = Get-Command iscc.exe -ErrorAction SilentlyContinue
    if ($onPath) { return $onPath.Source }
    foreach ($root in ${env:ProgramFiles(x86)}, $env:ProgramFiles, (Join-Path $env:LOCALAPPDATA 'Programs')) {
        $candidate = Join-Path $root 'Inno Setup 6\ISCC.exe'
        if ($root -and (Test-Path -LiteralPath $candidate)) { return $candidate }
    }
    return $null
}

if (-not $Version) { $Version = Get-WorkspaceVersion }
if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "Version must look like 1.2.3, got '$Version'." }

$suffix = if ($Unsigned) { '-UNSIGNED' } else { '' }
$packageName = "Folio-$Version-windows-x86_64$suffix"
$stageDirectory = Join-Path $OutputDirectory "stage\$packageName"
if (Test-Path -LiteralPath $stageDirectory) { Remove-Item -LiteralPath $stageDirectory -Recurse -Force }
New-Item -ItemType Directory -Path (Join-Path $stageDirectory 'integration') -Force | Out-Null

# Fail before the slow build if signing cannot work.
if (-not $Unsigned) {
    Write-Host 'Checking signing configuration...'
    & $signScript -Path (Join-Path $PSScriptRoot 'register-folio.ps1') -DryRun | Out-Null
}

if (-not $BinaryPath) {
    Push-Location $repositoryRoot
    $previousVersion = $env:FOLIO_RELEASE_VERSION
    try {
        $env:FOLIO_RELEASE_VERSION = $Version
        Invoke-Checked 'cargo' @('build', '--locked', '--release', '-p', 'folio')
    } finally {
        $env:FOLIO_RELEASE_VERSION = $previousVersion
        Pop-Location
    }
    $BinaryPath = Join-Path $repositoryRoot 'target\release\folio.exe'
}
if (-not (Test-Path -LiteralPath $BinaryPath -PathType Leaf)) { throw "Binary not found: $BinaryPath" }

Copy-Item -LiteralPath $BinaryPath -Destination (Join-Path $stageDirectory 'folio.exe')
Copy-Item -LiteralPath (Join-Path $repositoryRoot 'LICENSE') -Destination $stageDirectory
foreach ($script in 'register-folio.ps1', 'FolioRegistration.ps1') {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $script) -Destination (Join-Path $stageDirectory 'integration')
}

$signedFiles = @(
    (Join-Path $stageDirectory 'folio.exe'),
    (Join-Path $stageDirectory 'integration\register-folio.ps1'),
    (Join-Path $stageDirectory 'integration\FolioRegistration.ps1'))
if (-not $Unsigned) { & $signScript -Path $signedFiles }

$artifacts = [System.Collections.Generic.List[string]]::new()
$zipPath = Join-Path $OutputDirectory "$packageName.zip"
if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
Compress-Archive -Path (Join-Path $stageDirectory '*') -DestinationPath $zipPath
$artifacts.Add($zipPath)

if (-not $SkipInstaller) {
    $iscc = Find-Iscc
    if (-not $iscc) {
        if (-not $Unsigned) { throw 'Inno Setup (iscc.exe) not found; a release needs the installer. Install Inno Setup 6, set FOLIO_ISCC, or pass -SkipInstaller.' }
        Write-Warning 'Inno Setup not found: skipping the installer.'
    } else {
        $installerArguments = @("/DAppVersion=$Version", "/DSourceDirectory=$stageDirectory", "/DOutputDirectory=$OutputDirectory")
        if (-not $Unsigned) {
            # $q and $f are Inno Setup placeholders for a quote and the file to sign.
            $installerArguments += '/DSignedBuild=1'
            $installerArguments += '/Sfoliosign=powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File $q' + $signScript + '$q -Path $f'
        }
        $installerArguments += (Join-Path $PSScriptRoot 'folio.iss')
        Invoke-Checked $iscc $installerArguments
        $installerPath = Join-Path $OutputDirectory "Folio-$Version-windows-x86_64-setup.exe"
        if (-not (Test-Path -LiteralPath $installerPath)) { throw "Installer was not produced: $installerPath" }
        if ($Unsigned) {
            $unsignedInstaller = Join-Path $OutputDirectory "Folio-$Version-windows-x86_64-setup-UNSIGNED.exe"
            Move-Item -LiteralPath $installerPath -Destination $unsignedInstaller -Force
            $installerPath = $unsignedInstaller
        } else {
            & $signScript -Path $installerPath -VerifyOnly
        }
        $artifacts.Add($installerPath)
    }
}

$checksumLines = foreach ($artifact in $artifacts) {
    $hash = (Get-FileHash -LiteralPath $artifact -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $(Split-Path -Leaf $artifact)"
}
$checksumPath = Join-Path $OutputDirectory "SHA256SUMS$suffix.txt"
[System.IO.File]::WriteAllLines($checksumPath, [string[]] $checksumLines, [System.Text.UTF8Encoding]::new($false))

Write-Host ''
Write-Host "Built $packageName in $OutputDirectory"
$artifacts | ForEach-Object { Write-Host "  $_" }
Write-Host "  $checksumPath"
if ($Unsigned) { Write-Warning 'These files are UNSIGNED and must not be published.' }
