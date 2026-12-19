<#
.SYNOPSIS
    Adds or removes Folio's optional, per-user Windows shell integration.

.DESCRIPTION
    Register   Adds "Open in Folio" to the folder, drive and folder-background
               context menus (and optionally "Show in Folio" for files and the
               default folder action). Only HKCU\Software\Classes is written.
    Unregister Restores every value this script changed and removes the keys it
               created. Values changed by someone else afterwards are kept.
    Status     Shows whether the recorded entries are still in place.

    Use -DryRun to print what Register would write without changing anything.
    The undo journal lives in -StatePath (default %LOCALAPPDATA%\Folio\registration-state.json).

.EXAMPLE
    .\register-folio.ps1 -Action Register -ExecutablePath 'C:\Program Files\Folio\folio.exe'
.EXAMPLE
    .\register-folio.ps1 -Action Unregister
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Register', 'Unregister', 'Status')][string] $Action,
    # Defaults to folio.exe one folder above this script (the installed layout).
    [string] $ExecutablePath = (Join-Path (Split-Path -Parent $PSScriptRoot) 'folio.exe'),
    # Also make Folio the default action when another program opens a folder.
    [switch] $MakeDefaultFolderHandler,
    # Also add "Show in Folio" to the context menu of every file.
    [switch] $IncludeFileReveal,
    [string] $StatePath = (Join-Path $env:LOCALAPPDATA 'Folio\registration-state.json'),
    [switch] $DryRun
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'FolioRegistration.ps1')

$store = [WindowsRegistryStore]::new()

switch ($Action) {
    'Register' {
        if ($DryRun) {
            $plan = New-FolioRegistrationPlan -ExecutablePath $ExecutablePath `
                -MakeDefaultFolderHandler:$MakeDefaultFolderHandler -IncludeFileReveal:$IncludeFileReveal
            Write-Host 'Dry run: nothing will be written. Registration would set (HKCU\):'
            foreach ($entry in $plan.Entries) {
                $name = if ($entry.Name -eq '') { '(Default)' } else { $entry.Name }
                Write-Host "  $($entry.Key)  $name = $($entry.Data)"
            }
            break
        }
        if (-not (Test-Path -LiteralPath $ExecutablePath -PathType Leaf)) {
            throw "Folio executable not found: $ExecutablePath"
        }
        $result = Invoke-FolioRegistration -Store $store -ExecutablePath $ExecutablePath -StatePath $StatePath `
            -MakeDefaultFolderHandler:$MakeDefaultFolderHandler -IncludeFileReveal:$IncludeFileReveal
        foreach ($warning in $result.Warnings) { Write-Warning $warning }
        Write-Host "Registered Folio ($($result.WrittenValues) values). Undo with: register-folio.ps1 -Action Unregister"
    }
    'Unregister' {
        if ($DryRun) { Write-Host "Dry run: would restore the entries recorded in $StatePath"; break }
        $result = Invoke-FolioUnregistration -Store $store -StatePath $StatePath
        foreach ($warning in $result.Warnings) { Write-Warning $warning }
        if ($result.WasRegistered) { Write-Host 'Folio shell integration removed.' } else { Write-Host "Nothing to remove: no registration state at $StatePath" }
    }
    'Status' {
        $status = Get-FolioRegistrationStatus -Store $store -StatePath $StatePath
        if (-not $status.Registered) { Write-Host 'Folio shell integration is not registered.'; break }
        Write-Host "Registered for $($status.Executable)"
        foreach ($item in $status.Items) {
            $name = if ($item.Name -eq '') { '(Default)' } else { $item.Name }
            Write-Host ("  {0,-9} {1}  {2}" -f $item.State, $item.Key, $name)
        }
    }
}
