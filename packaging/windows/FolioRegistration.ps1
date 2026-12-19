# Reversible, per-user Windows shell registration for Folio.
#
# Dot-source this file; it only defines functions and two registry store
# classes. register-folio.ps1 is the command line entry point.
#
# Design rules
#   * Only HKEY_CURRENT_USER\Software\Classes is ever written. Nothing needs
#     administrator rights and other users are unaffected.
#   * Before the first write, everything that will be touched is recorded in a
#     journal file together with the previous value. Unregistering replays the
#     journal, so a crash or a failed registration can always be undone.
#   * A value that was changed by someone else after registration is left alone.
#   * Registry access goes through a "store" object, so the logic is tested
#     against MemoryRegistryStore without touching the real registry.

Set-StrictMode -Version 2.0

$script:ClassesRootDefault = 'Software\Classes'

# Registry paths in this file are relative to HKEY_CURRENT_USER.

class MemoryRegistryStore {
    [System.Collections.Generic.Dictionary[string, hashtable]] $Keys
    # Test hook: fail the Nth mutating call to prove that rollback works.
    [int] $FailOnWriteNumber = 0
    [int] $WriteCount = 0

    MemoryRegistryStore() {
        $this.Keys = [System.Collections.Generic.Dictionary[string, hashtable]]::new([System.StringComparer]::OrdinalIgnoreCase)
    }

    hidden [void] CountWrite() {
        $this.WriteCount++
        if ($this.FailOnWriteNumber -gt 0 -and $this.WriteCount -eq $this.FailOnWriteNumber) {
            throw "Simulated registry failure on write number $($this.WriteCount)"
        }
    }

    [bool] KeyExists([string] $Path) {
        return $this.Keys.ContainsKey($Path)
    }

    [bool] KeyIsEmpty([string] $Path) {
        if (-not $this.Keys.ContainsKey($Path)) { return $false }
        if ($this.Keys[$Path].Count -gt 0) { return $false }
        $childPrefix = $Path + '\'
        foreach ($other in $this.Keys.Keys) {
            if ($other.StartsWith($childPrefix, [System.StringComparison]::OrdinalIgnoreCase)) { return $false }
        }
        return $true
    }

    [void] CreateKey([string] $Path) {
        $this.CountWrite()
        $current = ''
        foreach ($part in $Path.Split('\')) {
            if ($current -eq '') { $current = $part } else { $current = $current + '\' + $part }
            if (-not $this.Keys.ContainsKey($current)) { $this.Keys[$current] = @{} }
        }
    }

    [void] DeleteKey([string] $Path) {
        $this.CountWrite()
        if (-not $this.KeyIsEmpty($Path)) { throw "Refusing to delete non-empty key $Path" }
        $this.Keys.Remove($Path) | Out-Null
    }

    [object] GetValue([string] $Path, [string] $Name) {
        if (-not $this.Keys.ContainsKey($Path)) { return $null }
        $values = $this.Keys[$Path]
        if (-not $values.ContainsKey($Name)) { return $null }
        return @{ Kind = $values[$Name].Kind; Data = $values[$Name].Data }
    }

    [void] SetValue([string] $Path, [string] $Name, [string] $Kind, [string] $Data) {
        $this.CountWrite()
        if (-not $this.Keys.ContainsKey($Path)) { throw "Key does not exist: $Path" }
        $this.Keys[$Path][$Name] = @{ Kind = $Kind; Data = $Data }
    }

    [void] DeleteValue([string] $Path, [string] $Name) {
        $this.CountWrite()
        if ($this.Keys.ContainsKey($Path)) { $this.Keys[$Path].Remove($Name) | Out-Null }
    }

    # Stable text form used by tests to compare whole stores.
    [string[]] Snapshot() {
        $lines = [System.Collections.Generic.List[string]]::new()
        foreach ($path in ($this.Keys.Keys | Sort-Object)) {
            $lines.Add("[$path]")
            foreach ($name in ($this.Keys[$path].Keys | Sort-Object)) {
                $value = $this.Keys[$path][$name]
                $lines.Add("$path|$name|$($value.Kind)|$($value.Data)")
            }
        }
        return $lines.ToArray()
    }
}

# The real registry. It refuses every path outside HKCU\Software\Classes so a
# damaged or hand-edited journal cannot make Folio touch anything else.
class WindowsRegistryStore {
    hidden [void] AssertPermittedPath([string] $Path) {
        if ($Path -notlike 'Software\Classes\*' -or $Path.Contains('..')) {
            throw "Refusing to access registry path outside HKCU\Software\Classes: $Path"
        }
    }

    [bool] KeyExists([string] $Path) {
        # The Classes root itself may be probed (read-only), never modified.
        if ($Path -ne 'Software\Classes') { $this.AssertPermittedPath($Path) }
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($Path)
        if ($null -eq $key) { return $false }
        $key.Dispose()
        return $true
    }

    [bool] KeyIsEmpty([string] $Path) {
        $this.AssertPermittedPath($Path)
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($Path)
        if ($null -eq $key) { return $false }
        try { return ($key.SubKeyCount -eq 0 -and $key.ValueCount -eq 0) } finally { $key.Dispose() }
    }

    [void] CreateKey([string] $Path) {
        $this.AssertPermittedPath($Path)
        [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($Path).Dispose()
    }

    # Non-recursive: fails if the key still has children.
    [void] DeleteKey([string] $Path) {
        $this.AssertPermittedPath($Path)
        [Microsoft.Win32.Registry]::CurrentUser.DeleteSubKey($Path, $false)
    }

    [object] GetValue([string] $Path, [string] $Name) {
        $this.AssertPermittedPath($Path)
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($Path)
        if ($null -eq $key) { return $null }
        try {
            $exists = $false
            foreach ($existingName in $key.GetValueNames()) {
                if ($existingName -ieq $Name) { $exists = $true }
            }
            if (-not $exists) { return $null }
            $kind = $key.GetValueKind($Name)
            if ($kind -ne [Microsoft.Win32.RegistryValueKind]::String -and $kind -ne [Microsoft.Win32.RegistryValueKind]::ExpandString) {
                throw "Unsupported registry value type $kind at $Path ($Name); refusing to overwrite it."
            }
            $data = $key.GetValue($Name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            return @{ Kind = $kind.ToString(); Data = [string] $data }
        } finally { $key.Dispose() }
    }

    [void] SetValue([string] $Path, [string] $Name, [string] $Kind, [string] $Data) {
        $this.AssertPermittedPath($Path)
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($Path, $true)
        if ($null -eq $key) { throw "Key does not exist: $Path" }
        try { $key.SetValue($Name, $Data, [Microsoft.Win32.RegistryValueKind]$Kind) } finally { $key.Dispose() }
    }

    [void] DeleteValue([string] $Path, [string] $Name) {
        $this.AssertPermittedPath($Path)
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($Path, $true)
        if ($null -eq $key) { return }
        try { $key.DeleteValue($Name, $false) } finally { $key.Dispose() }
    }
}

function Assert-FolioExecutablePath {
    param([Parameter(Mandatory)][string] $ExecutablePath)

    # The path ends up inside shell command lines, so be strict instead of escaping.
    if ($ExecutablePath -notmatch '^[A-Za-z]:\\') {
        throw "ExecutablePath must be an absolute local path such as C:\Program Files\Folio\folio.exe: $ExecutablePath"
    }
    if ($ExecutablePath -match '["%\x00-\x1f]') {
        throw 'ExecutablePath must not contain quotes, percent signs or control characters.'
    }
    if ($ExecutablePath -notmatch '\.exe$') {
        throw "ExecutablePath must name an .exe file: $ExecutablePath"
    }
    if ([System.IO.Path]::GetFullPath($ExecutablePath) -cne $ExecutablePath) {
        throw "ExecutablePath must be normalized (no '..', '.', or forward slashes): $ExecutablePath"
    }
}

# Returns the ordered list of values Folio would write.
# Every value is a string; commands follow the CLI contract
# `folio --open PATH` and `folio --reveal PATH`.
function New-FolioRegistrationPlan {
    param(
        [Parameter(Mandatory)][string] $ExecutablePath,
        [string] $ClassesRoot = $script:ClassesRootDefault,
        [switch] $MakeDefaultFolderHandler,
        [switch] $IncludeFileReveal
    )
    Assert-FolioExecutablePath -ExecutablePath $ExecutablePath
    $quotedExecutable = '"' + $ExecutablePath + '"'
    $entries = [System.Collections.Generic.List[object]]::new()

    function Add-Verb($Target, $VerbName, $Label, $Arguments) {
        $verbKey = "$ClassesRoot\$Target\$VerbName"
        $entries.Add(@{ Key = $verbKey; Name = ''; Data = $Label })
        $entries.Add(@{ Key = "$verbKey\command"; Name = ''; Data = "$quotedExecutable $Arguments" })
    }

    Add-Verb 'Directory\shell' 'Folio' 'Open in Folio' '--open "%1"'
    # A drive root ends in a backslash, which would escape the closing quote.
    Add-Verb 'Directory\Background\shell' 'Folio' 'Open in Folio' '--open "%V\."'
    Add-Verb 'Drive\shell' 'Folio' 'Open in Folio' '--open "%1\."'

    if ($IncludeFileReveal) {
        Add-Verb '*\shell' 'FolioReveal' 'Show in Folio' '--reveal "%1"'
    }
    if ($MakeDefaultFolderHandler) {
        # The default value of a "shell" key names the verb used for a plain
        # open, which makes Folio the target of ShellExecute on a folder.
        $entries.Add(@{ Key = "$ClassesRoot\Directory\shell"; Name = ''; Data = 'Folio' })
        $entries.Add(@{ Key = "$ClassesRoot\Drive\shell"; Name = ''; Data = 'Folio' })
    }
    return [pscustomobject] @{
        ClassesRoot = $ClassesRoot
        Entries     = $entries.ToArray()
    }
}

# Keys between $ClassesRoot (exclusive) and $Key (inclusive), shallowest first.
function Get-FolioKeyChain {
    param([string] $Key, [string] $ClassesRoot)
    $prefix = $ClassesRoot + '\'
    if (-not $Key.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Key $Key is not below $ClassesRoot"
    }
    $chain = [System.Collections.Generic.List[string]]::new()
    $current = $ClassesRoot
    foreach ($part in $Key.Substring($prefix.Length).Split('\')) {
        $current = "$current\$part"
        $chain.Add($current)
    }
    return $chain.ToArray()
}

function Test-FolioValueEqual {
    param($Left, $Right)
    if ($null -eq $Left -or $null -eq $Right) { return ($null -eq $Left -and $null -eq $Right) }
    return ($Left.Kind -eq $Right.Kind -and $Left.Data -ceq $Right.Data)
}

# Reads the current state of everything the plan touches. Nothing is written.
function New-FolioJournal {
    param($Store, $Plan, [string] $ExecutablePath)

    $createdKeys = [System.Collections.Generic.List[string]]::new()
    $seenKeys = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    $values = [System.Collections.Generic.List[object]]::new()

    foreach ($entry in $Plan.Entries) {
        foreach ($key in (Get-FolioKeyChain -Key $entry.Key -ClassesRoot $Plan.ClassesRoot)) {
            if ($seenKeys.Add($key) -and -not $Store.KeyExists($key)) { $createdKeys.Add($key) }
        }
        $previous = $Store.GetValue($entry.Key, $entry.Name)
        $previousRecord = $null
        if ($null -ne $previous) { $previousRecord = [ordered] @{ kind = $previous.Kind; data = $previous.Data } }
        $values.Add([ordered] @{
                key      = $entry.Key
                name     = $entry.Name
                previous = $previousRecord
                written  = [ordered] @{ kind = 'String'; data = $entry.Data }
            })
    }
    return [ordered] @{
        schema       = 1
        created_utc  = [DateTime]::UtcNow.ToString('o')
        executable   = $ExecutablePath
        classes_root = $Plan.ClassesRoot
        created_keys = $createdKeys.ToArray()
        values       = $values.ToArray()
    }
}

function Save-FolioJournalFile {
    param($Journal, [string] $StatePath)
    $directory = Split-Path -Parent $StatePath
    if ($directory -and -not (Test-Path -LiteralPath $directory)) {
        New-Item -ItemType Directory -Path $directory | Out-Null
    }
    $json = ConvertTo-Json -InputObject $Journal -Depth 6
    # Write a sibling and move it over, so a crash never leaves a half-written journal.
    $temporaryPath = "$StatePath.tmp"
    [System.IO.File]::WriteAllText($temporaryPath, $json, [System.Text.UTF8Encoding]::new($false))
    Move-Item -LiteralPath $temporaryPath -Destination $StatePath -Force
}

# Loads a journal and rejects anything that could reach outside HKCU\Software\Classes.
function Read-FolioJournalFile {
    param([string] $StatePath)
    $journal = Get-Content -LiteralPath $StatePath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($journal.schema -ne 1) { throw "Unsupported registration state schema '$($journal.schema)' in $StatePath" }

    $allowedPrefix = 'Software\Classes\'
    $keysToCheck = @($journal.created_keys) + @($journal.values | ForEach-Object { $_.key })
    foreach ($key in $keysToCheck) {
        if (-not ([string] $key).StartsWith($allowedPrefix, [System.StringComparison]::OrdinalIgnoreCase) -or ([string] $key).Contains('..')) {
            throw "Registration state $StatePath names a key outside HKCU\Software\Classes ('$key'); refusing to use it."
        }
    }
    foreach ($value in @($journal.values)) {
        if ($value.written.kind -ne 'String') { throw "Registration state $StatePath contains an unsupported value type." }
    }
    return $journal
}

# Undoes a journal. Safe to run repeatedly and on a partially applied journal.
# Returns warnings for anything that was deliberately left alone.
function Restore-FolioJournal {
    param($Store, $Journal)
    $warnings = [System.Collections.Generic.List[string]]::new()

    $values = @($Journal.values)
    for ($index = $values.Count - 1; $index -ge 0; $index--) {
        $value = $values[$index]
        $current = $Store.GetValue($value.key, $value.name)
        if ($null -eq $current) { continue }

        $written = @{ Kind = $value.written.kind; Data = $value.written.data }
        $previous = $null
        if ($null -ne $value.previous) { $previous = @{ Kind = $value.previous.kind; Data = $value.previous.data } }

        if (Test-FolioValueEqual $current $written) {
            if ($null -ne $previous) {
                $Store.SetValue($value.key, $value.name, $previous.Kind, $previous.Data)
            } else {
                $Store.DeleteValue($value.key, $value.name)
            }
        } elseif (-not (Test-FolioValueEqual $current $previous)) {
            $warnings.Add("Left $($value.key) '$($value.name)' alone because it changed after Folio wrote it.")
        }
    }

    $createdKeys = @($Journal.created_keys)
    for ($index = $createdKeys.Count - 1; $index -ge 0; $index--) {
        $key = $createdKeys[$index]
        if (-not $Store.KeyExists($key)) { continue }
        if ($Store.KeyIsEmpty($key)) {
            $Store.DeleteKey($key)
        } else {
            $warnings.Add("Left $key in place because it still contains entries that Folio did not create.")
        }
    }
    return $warnings.ToArray()
}

function Invoke-FolioRegistration {
    param(
        [Parameter(Mandatory)] $Store,
        [Parameter(Mandatory)][string] $ExecutablePath,
        [Parameter(Mandatory)][string] $StatePath,
        [string] $ClassesRoot = $script:ClassesRootDefault,
        [switch] $MakeDefaultFolderHandler,
        [switch] $IncludeFileReveal
    )
    $plan = New-FolioRegistrationPlan -ExecutablePath $ExecutablePath -ClassesRoot $ClassesRoot `
        -MakeDefaultFolderHandler:$MakeDefaultFolderHandler -IncludeFileReveal:$IncludeFileReveal

    # Registering again with different options starts from a clean slate.
    $warnings = [System.Collections.Generic.List[string]]::new()
    if (Test-Path -LiteralPath $StatePath) {
        $previousResult = Invoke-FolioUnregistration -Store $Store -StatePath $StatePath
        $warnings.AddRange([string[]] @($previousResult.Warnings))
    }

    $journal = New-FolioJournal -Store $Store -Plan $plan -ExecutablePath $ExecutablePath
    Save-FolioJournalFile -Journal $journal -StatePath $StatePath
    $savedJournal = Read-FolioJournalFile -StatePath $StatePath

    try {
        foreach ($key in @($savedJournal.created_keys)) { $Store.CreateKey($key) }
        foreach ($value in @($savedJournal.values)) {
            $Store.SetValue($value.key, $value.name, $value.written.kind, $value.written.data)
        }
    } catch {
        $failure = $_
        try {
            Restore-FolioJournal -Store $Store -Journal $savedJournal | Out-Null
            Remove-Item -LiteralPath $StatePath -Force
        } catch {
            # Keep the journal so Unregister can finish the job later.
            throw "Registration failed ($($failure.Exception.Message)) and rollback also failed ($($_.Exception.Message)). Run register-folio.ps1 -Action Unregister to retry."
        }
        throw "Registration failed and was rolled back: $($failure.Exception.Message)"
    }
    return [pscustomobject] @{ WrittenValues = @($savedJournal.values).Count; Warnings = $warnings.ToArray() }
}

function Invoke-FolioUnregistration {
    param(
        [Parameter(Mandatory)] $Store,
        [Parameter(Mandatory)][string] $StatePath
    )
    if (-not (Test-Path -LiteralPath $StatePath)) {
        return [pscustomobject] @{ WasRegistered = $false; Warnings = @() }
    }
    $journal = Read-FolioJournalFile -StatePath $StatePath
    $warnings = Restore-FolioJournal -Store $Store -Journal $journal
    Remove-Item -LiteralPath $StatePath -Force
    return [pscustomobject] @{ WasRegistered = $true; Warnings = @($warnings) }
}

# Reports, per recorded value, whether it is still what Folio wrote.
function Get-FolioRegistrationStatus {
    param(
        [Parameter(Mandatory)] $Store,
        [Parameter(Mandatory)][string] $StatePath
    )
    if (-not (Test-Path -LiteralPath $StatePath)) {
        return [pscustomobject] @{ Registered = $false; Items = @() }
    }
    $journal = Read-FolioJournalFile -StatePath $StatePath
    $items = foreach ($value in @($journal.values)) {
        $current = $Store.GetValue($value.key, $value.name)
        $state = 'missing'
        if ($null -ne $current) {
            $state = if ($current.Data -ceq $value.written.data) { 'intact' } else { 'modified' }
        }
        [pscustomobject] @{ Key = $value.key; Name = $value.name; State = $state }
    }
    return [pscustomobject] @{ Registered = $true; Executable = $journal.executable; Items = @($items) }
}
