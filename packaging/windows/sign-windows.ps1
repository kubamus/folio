<#
.SYNOPSIS
    Authenticode-signs (or verifies) Windows release files with signtool.

.DESCRIPTION
    No credentials are stored in the repository. Choose exactly one signing
    method, either with parameters or with the matching FOLIO_SIGN_* variable:

      -CertificateThumbprint  FOLIO_SIGN_CERT_THUMBPRINT   certificate (software, smart card or HSM) in the Windows store
      -PfxPath                FOLIO_SIGN_PFX_PATH          PFX file; the password is read from FOLIO_SIGN_PFX_PASSWORD
      -DlibPath + -DlibMetadataPath
                              FOLIO_SIGN_DLIB_PATH, FOLIO_SIGN_DLIB_METADATA
                                                           a signtool dlib such as Azure Artifact Signing

    Every file is signed with SHA-256 and an RFC 3161 timestamp, then checked
    with `signtool verify /pa`. Prefer the thumbprint or dlib methods: signtool
    takes a PFX password on its command line, where other local processes can
    see it while it runs.

    FOLIO_SIGNTOOL overrides the signtool location. -DryRun prints the commands
    with secrets hidden. -VerifyOnly checks existing signatures without signing.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string[]] $Path,
    [string] $CertificateThumbprint = $env:FOLIO_SIGN_CERT_THUMBPRINT,
    [switch] $UseMachineStore,
    [string] $PfxPath = $env:FOLIO_SIGN_PFX_PATH,
    [string] $DlibPath = $env:FOLIO_SIGN_DLIB_PATH,
    [string] $DlibMetadataPath = $env:FOLIO_SIGN_DLIB_METADATA,
    [string] $TimestampUrl = $(if ($env:FOLIO_SIGN_TIMESTAMP_URL) { $env:FOLIO_SIGN_TIMESTAMP_URL } else { 'http://timestamp.digicert.com' }),
    [string] $Description = 'Folio',
    [switch] $VerifyOnly,
    [switch] $DryRun
)

$ErrorActionPreference = 'Stop'

function Find-SignTool {
    if ($env:FOLIO_SIGNTOOL) { return $env:FOLIO_SIGNTOOL }
    $onPath = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($onPath) { return $onPath.Source }
    $kitsRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    if (Test-Path -LiteralPath $kitsRoot) {
        $candidate = Get-ChildItem -Path $kitsRoot -Recurse -Filter signtool.exe -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\x64\\' } |
            Sort-Object FullName -Descending |
            Select-Object -First 1
        if ($candidate) { return $candidate.FullName }
    }
    throw 'signtool.exe not found. Install the Windows SDK or set FOLIO_SIGNTOOL.'
}

function Get-SigningArguments {
    $methods = @()
    if ($CertificateThumbprint) { $methods += 'thumbprint' }
    if ($PfxPath) { $methods += 'pfx' }
    if ($DlibPath -or $DlibMetadataPath) { $methods += 'dlib' }
    if ($methods.Count -ne 1) {
        throw "Choose exactly one signing method (thumbprint, PFX or dlib); found $($methods.Count). See Get-Help $PSCommandPath."
    }
    switch ($methods[0]) {
        'thumbprint' {
            if ($CertificateThumbprint -notmatch '^[0-9A-Fa-f]{40}$') { throw 'CertificateThumbprint must be 40 hexadecimal characters.' }
            $arguments = @('/sha1', $CertificateThumbprint)
            if ($UseMachineStore) { $arguments += '/sm' }
            return , $arguments
        }
        'pfx' {
            if (-not $env:FOLIO_SIGN_PFX_PASSWORD) { throw 'Set FOLIO_SIGN_PFX_PASSWORD for PFX signing.' }
            if (-not (Test-Path -LiteralPath $PfxPath -PathType Leaf)) { throw "PFX file not found: $PfxPath" }
            return , @('/f', $PfxPath, '/p', $env:FOLIO_SIGN_PFX_PASSWORD)
        }
        'dlib' {
            if (-not ($DlibPath -and $DlibMetadataPath)) { throw 'Dlib signing needs both -DlibPath and -DlibMetadataPath.' }
            return , @('/dlib', $DlibPath, '/dmdf', $DlibMetadataPath)
        }
    }
}

# Hides the PFX password when a command line is shown.
function Format-CommandForDisplay([string] $Tool, [string[]] $Arguments) {
    $shown = for ($index = 0; $index -lt $Arguments.Count; $index++) {
        if ($index -gt 0 -and $Arguments[$index - 1] -eq '/p') { '********' } else { $Arguments[$index] }
    }
    return "$Tool $($shown -join ' ')"
}

function Invoke-SignTool([string] $Tool, [string[]] $Arguments) {
    Write-Host (Format-CommandForDisplay $Tool $Arguments)
    if ($DryRun) { return }
    & $Tool @Arguments
    if ($LASTEXITCODE -ne 0) { throw "signtool failed with exit code $LASTEXITCODE" }
}

$files = foreach ($item in $Path) {
    if (-not $DryRun -and -not (Test-Path -LiteralPath $item -PathType Leaf)) { throw "File not found: $item" }
    $item
}

$signtool = if ($DryRun -and -not $env:FOLIO_SIGNTOOL) { 'signtool.exe' } else { Find-SignTool }

foreach ($file in $files) {
    if (-not $VerifyOnly) {
        $signArguments = @('sign', '/fd', 'SHA256', '/td', 'SHA256', '/tr', $TimestampUrl, '/d', $Description) + (Get-SigningArguments) + @($file)
        Invoke-SignTool $signtool $signArguments
    }
    Invoke-SignTool $signtool @('verify', '/pa', $file)
}
