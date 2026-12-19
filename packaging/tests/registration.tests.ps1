# Tests for packaging/windows/FolioRegistration.ps1 and register-folio.ps1.
#
# They run against MemoryRegistryStore, so the real registry is never written.
# The only real-registry calls are read-only smoke checks and a refusal test.
# Runs on Windows PowerShell 5.1 and PowerShell 7.
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

if ($env:OS -ne 'Windows_NT') {
    Write-Host 'SKIP registration tests: Windows only'
    exit 77
}

$windowsDirectory = Join-Path (Split-Path -Parent $PSScriptRoot) 'windows'
. (Join-Path $windowsDirectory 'FolioRegistration.ps1')

$failures = [System.Collections.Generic.List[string]]::new()
$passed = 0
$exe = 'C:\Program Files\Folio\folio.exe'
$workDirectory = Join-Path ([System.IO.Path]::GetTempPath()) ("folio-registration-tests-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $workDirectory | Out-Null

function Test-Case {
    param([string] $Name, [scriptblock] $Body)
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
function Assert-Equal($Expected, $Actual, $Message) {
    if ($Expected -cne $Actual) { throw "$Message`n  expected: $Expected`n  actual:   $Actual" }
}
function Assert-Throws([scriptblock] $Body, [string] $Pattern) {
    $thrown = $null
    try { & $Body } catch { $thrown = $_.Exception.Message }
    if ($null -eq $thrown) { throw "Expected an error matching '$Pattern' but nothing was thrown" }
    if ($thrown -notmatch $Pattern) { throw "Error '$thrown' does not match '$Pattern'" }
}

# A store that looks like a typical HKCU: Software\Classes exists, Directory does not.
function New-SeededStore {
    $store = [MemoryRegistryStore]::new()
    $store.CreateKey('Software\Classes')
    $store.WriteCount = 0
    return $store
}
function New-StatePath { Join-Path $workDirectory ([guid]::NewGuid().ToString('N') + '.json') }

try {
    Write-Host 'Plan'
    Test-Case 'plan writes only below Software\Classes and quotes the executable' {
        $plan = New-FolioRegistrationPlan -ExecutablePath $exe -MakeDefaultFolderHandler -IncludeFileReveal
        foreach ($entry in $plan.Entries) {
            Assert-True ($entry.Key.StartsWith('Software\Classes\')) "key $($entry.Key) is outside Software\Classes"
            Assert-True ($entry.Key -notmatch 'HKEY_LOCAL_MACHINE|HKLM') 'must not touch HKLM'
        }
        $commands = @($plan.Entries | Where-Object { $_.Key.EndsWith('\command') } | ForEach-Object { $_.Data })
        Assert-Equal 4 $commands.Count 'one command per verb'
        foreach ($command in $commands) {
            Assert-True ($command.StartsWith('"C:\Program Files\Folio\folio.exe" --')) "command is not quoted: $command"
        }
    }
    Test-Case 'plan follows the folio --open / --reveal contract' {
        $plan = New-FolioRegistrationPlan -ExecutablePath $exe -IncludeFileReveal
        $byKey = @{}
        foreach ($entry in $plan.Entries) { $byKey[$entry.Key] = $entry.Data }
        Assert-Equal '"C:\Program Files\Folio\folio.exe" --open "%1"' $byKey['Software\Classes\Directory\shell\Folio\command'] 'directory'
        Assert-Equal '"C:\Program Files\Folio\folio.exe" --open "%V\."' $byKey['Software\Classes\Directory\Background\shell\Folio\command'] 'background'
        Assert-Equal '"C:\Program Files\Folio\folio.exe" --open "%1\."' $byKey['Software\Classes\Drive\shell\Folio\command'] 'drive'
        Assert-Equal '"C:\Program Files\Folio\folio.exe" --reveal "%1"' $byKey['Software\Classes\*\shell\FolioReveal\command'] 'file reveal'
    }
    Test-Case 'optional entries are absent by default' {
        $plan = New-FolioRegistrationPlan -ExecutablePath $exe
        Assert-Equal 6 $plan.Entries.Count 'three verbs, two values each'
        Assert-True (-not (@($plan.Entries | Where-Object { $_.Key -like '*FolioReveal*' }))) 'file reveal should be opt-in'
        Assert-True (-not (@($plan.Entries | Where-Object { $_.Key -in 'Software\Classes\Directory\shell', 'Software\Classes\Drive\shell' }))) 'default handler should be opt-in'
    }
    Test-Case 'unsafe executable paths are rejected' {
        foreach ($bad in 'folio.exe', '.\folio.exe', 'C:\a\..\b\folio.exe', 'C:/x/folio.exe', 'C:\x\folio.txt',
            'C:\x\fo"lio.exe', 'C:\%1\folio.exe', '\\server\share\folio.exe', "C:\x\fo`nlio.exe") {
            Assert-Throws { New-FolioRegistrationPlan -ExecutablePath $bad } 'ExecutablePath'
        }
    }

    Write-Host 'Register and unregister'
    Test-Case 'register then unregister restores an empty store exactly' {
        $store = New-SeededStore
        $before = $store.Snapshot()
        $state = New-StatePath
        Invoke-FolioRegistration -Store $store -ExecutablePath $exe -StatePath $state -MakeDefaultFolderHandler -IncludeFileReveal | Out-Null
        Assert-True (Test-Path $state) 'journal must exist while registered'
        Assert-Equal '"C:\Program Files\Folio\folio.exe" --open "%1"' $store.GetValue('Software\Classes\Directory\shell\Folio\command', '').Data 'command written'
        Assert-Equal 'Folio' $store.GetValue('Software\Classes\Directory\shell', '').Data 'default verb written'
        $result = Invoke-FolioUnregistration -Store $store -StatePath $state
        Assert-True $result.WasRegistered 'was registered'
        Assert-Equal 0 $result.Warnings.Count 'no warnings'
        Assert-Equal ($before -join "`n") ($store.Snapshot() -join "`n") 'store must be identical after unregister'
        Assert-True (-not (Test-Path $state)) 'journal removed'
    }
    Test-Case 'existing user values are preserved and restored' {
        $store = New-SeededStore
        foreach ($key in 'Software\Classes\Directory', 'Software\Classes\Directory\shell', 'Software\Classes\Directory\shell\Folio', 'Software\Classes\Directory\shell\Folio\command') { $store.CreateKey($key) }
        $store.SetValue('Software\Classes\Directory\shell', '', 'String', 'find')
        $store.SetValue('Software\Classes\Directory\shell\Folio', '', 'String', 'Their own Folio verb')
        $store.SetValue('Software\Classes\Directory\shell\Folio', 'Extended', 'String', '')
        $before = $store.Snapshot()
        $state = New-StatePath
        Invoke-FolioRegistration -Store $store -ExecutablePath $exe -StatePath $state -MakeDefaultFolderHandler | Out-Null
        Assert-Equal 'Folio' $store.GetValue('Software\Classes\Directory\shell', '').Data 'default verb overridden while registered'
        Invoke-FolioUnregistration -Store $store -StatePath $state | Out-Null
        Assert-Equal ($before -join "`n") ($store.Snapshot() -join "`n") 'previous values must come back unchanged'
    }
    Test-Case 'values changed after registration are not overwritten' {
        $store = New-SeededStore
        $state = New-StatePath
        Invoke-FolioRegistration -Store $store -ExecutablePath $exe -StatePath $state -MakeDefaultFolderHandler | Out-Null
        $store.SetValue('Software\Classes\Directory\shell', '', 'String', 'SomeOtherApp')
        $store.CreateKey('Software\Classes\Directory\shell\Other')
        $result = Invoke-FolioUnregistration -Store $store -StatePath $state
        Assert-Equal 'SomeOtherApp' $store.GetValue('Software\Classes\Directory\shell', '').Data 'foreign default kept'
        Assert-True $store.KeyExists('Software\Classes\Directory\shell\Other') 'foreign key kept'
        Assert-True (-not $store.KeyExists('Software\Classes\Directory\shell\Folio')) 'our verb removed'
        Assert-True ($result.Warnings.Count -ge 2) "expected warnings for the modified value and the non-empty key, got $($result.Warnings.Count)"
    }
    Test-Case 'unregister is idempotent' {
        $store = New-SeededStore
        $state = New-StatePath
        Invoke-FolioRegistration -Store $store -ExecutablePath $exe -StatePath $state | Out-Null
        Invoke-FolioUnregistration -Store $store -StatePath $state | Out-Null
        $second = Invoke-FolioUnregistration -Store $store -StatePath $state
        Assert-True (-not $second.WasRegistered) 'second unregister is a no-op'
    }
    Test-Case 're-registering with other options leaves no stale entries' {
        $store = New-SeededStore
        $before = $store.Snapshot()
        $state = New-StatePath
        Invoke-FolioRegistration -Store $store -ExecutablePath $exe -StatePath $state -MakeDefaultFolderHandler -IncludeFileReveal | Out-Null
        Invoke-FolioRegistration -Store $store -ExecutablePath 'D:\Apps\folio.exe' -StatePath $state | Out-Null
        Assert-True (-not $store.KeyExists('Software\Classes\*\shell\FolioReveal')) 'reveal verb must be gone'
        Assert-True ($null -eq $store.GetValue('Software\Classes\Directory\shell', '')) 'default handler must be gone'
        Assert-True ($store.GetValue('Software\Classes\Directory\shell\Folio\command', '').Data.StartsWith('"D:\Apps\folio.exe"')) 'new path used'
        Invoke-FolioUnregistration -Store $store -StatePath $state | Out-Null
        Assert-Equal ($before -join "`n") ($store.Snapshot() -join "`n") 'clean after final unregister'
    }

    Write-Host 'Failure handling'
    Test-Case 'a failure at any write rolls everything back' {
        $probe = New-SeededStore
        Invoke-FolioRegistration -Store $probe -ExecutablePath $exe -StatePath (New-StatePath) -MakeDefaultFolderHandler -IncludeFileReveal | Out-Null
        $totalWrites = $probe.WriteCount
        Assert-True ($totalWrites -gt 10) 'sanity: registration performs many writes'
        foreach ($failAt in 1..$totalWrites) {
            $store = New-SeededStore
            $store.SetValue('Software\Classes', 'Marker', 'String', 'keep') ; $store.WriteCount = 0
            $before = $store.Snapshot()
            $state = New-StatePath
            $store.FailOnWriteNumber = $failAt
            Assert-Throws { Invoke-FolioRegistration -Store $store -ExecutablePath $exe -StatePath $state -MakeDefaultFolderHandler -IncludeFileReveal } 'rolled back'
            $store.FailOnWriteNumber = 0
            Assert-Equal ($before -join "`n") ($store.Snapshot() -join "`n") "store changed after failure at write $failAt"
            Assert-True (-not (Test-Path $state)) "journal left behind after failure at write $failAt"
        }
    }
    Test-Case 'a damaged journal naming foreign keys is refused' {
        $state = New-StatePath
        $journal = [ordered] @{ schema = 1; created_keys = @('Software\Microsoft\Windows'); values = @(); executable = $exe; classes_root = 'Software\Classes' }
        [System.IO.File]::WriteAllText($state, (ConvertTo-Json -InputObject $journal -Depth 5))
        Assert-Throws { Invoke-FolioUnregistration -Store (New-SeededStore) -StatePath $state } 'outside HKCU'
        Assert-True (Test-Path $state) 'journal kept for inspection'
    }
    Test-Case 'an unknown journal schema is refused' {
        $state = New-StatePath
        [System.IO.File]::WriteAllText($state, '{"schema":2,"created_keys":[],"values":[]}')
        Assert-Throws { Invoke-FolioUnregistration -Store (New-SeededStore) -StatePath $state } 'Unsupported'
    }

    Write-Host 'Status'
    Test-Case 'status reports intact and modified entries' {
        $store = New-SeededStore
        $state = New-StatePath
        Assert-True (-not (Get-FolioRegistrationStatus -Store $store -StatePath $state).Registered) 'unregistered at first'
        Invoke-FolioRegistration -Store $store -ExecutablePath $exe -StatePath $state | Out-Null
        $status = Get-FolioRegistrationStatus -Store $store -StatePath $state
        Assert-True $status.Registered 'registered'
        Assert-True (@($status.Items | Where-Object { $_.State -ne 'intact' }).Count -eq 0) 'all intact'
        $store.SetValue('Software\Classes\Directory\shell\Folio\command', '', 'String', 'hijacked')
        $status = Get-FolioRegistrationStatus -Store $store -StatePath $state
        Assert-Equal 1 @($status.Items | Where-Object { $_.State -eq 'modified' }).Count 'one modified entry'
    }

    Write-Host 'Real registry guard (read-only)'
    Test-Case 'the real store refuses paths outside HKCU\Software\Classes' {
        $real = [WindowsRegistryStore]::new()
        foreach ($path in 'Software\Microsoft\Windows\CurrentVersion\Run', 'System\CurrentControlSet', 'Software\Classes\..\Run') {
            Assert-Throws { $real.SetValue($path, 'x', 'String', 'y') } 'Refusing'
            Assert-Throws { $real.CreateKey($path) } 'Refusing'
            Assert-Throws { $real.DeleteKey($path) } 'Refusing'
        }
    }
    Test-Case 'the real store can read a key that always exists' {
        $real = [WindowsRegistryStore]::new()
        Assert-True ($real.KeyExists('Software\Classes') -eq $true) 'HKCU\Software\Classes exists'
        Assert-True ($real.KeyExists('Software\Classes\FolioNoSuchKey' + [guid]::NewGuid().ToString('N')) -eq $false) 'unknown key is absent'
    }

    Write-Host 'Command line script (no registry writes)'
    Test-Case 'register-folio.ps1 -DryRun lists the plan and writes no journal' {
        $state = New-StatePath
        $script = Join-Path $windowsDirectory 'register-folio.ps1'
        $output = & $script -Action Register -ExecutablePath $exe -StatePath $state -DryRun 6>&1 | Out-String
        Assert-True ($output -match 'Dry run') 'dry run banner'
        Assert-True ($output -match 'Directory\\shell\\Folio\\command') 'plan listed'
        Assert-True (-not (Test-Path $state)) 'no journal written'
    }
    Test-Case 'register-folio.ps1 Unregister and Status with no journal change nothing' {
        $state = New-StatePath
        $script = Join-Path $windowsDirectory 'register-folio.ps1'
        $output = & $script -Action Unregister -StatePath $state 6>&1 | Out-String
        Assert-True ($output -match 'Nothing to remove') 'unregister no-op'
        $output = & $script -Action Status -StatePath $state 6>&1 | Out-String
        Assert-True ($output -match 'not registered') 'status'
    }
    Test-Case 'register-folio.ps1 refuses a missing executable before writing anything' {
        $state = New-StatePath
        $script = Join-Path $windowsDirectory 'register-folio.ps1'
        Assert-Throws { & $script -Action Register -ExecutablePath 'C:\FolioDoesNotExist\folio.exe' -StatePath $state } 'not found'
        Assert-True (-not (Test-Path $state)) 'no journal written'
    }
} finally {
    Remove-Item -LiteralPath $workDirectory -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ''
Write-Host "registration tests: $passed passed, $($failures.Count) failed"
if ($failures.Count -gt 0) { $failures | ForEach-Object { Write-Host "  $_" }; exit 1 }
exit 0
