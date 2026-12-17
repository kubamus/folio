# Run with PowerShell 7 from a local checkout after building the release app.
# This probe opens one real Folio window and queries only its accessibility tree.
param(
    [ValidateRange(1, 300)]
    [int]$IdleSeconds = 30
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes

function Wait-FolioControl {
    param($Window, [string]$Name, $ControlType)

    $condition = [System.Windows.Automation.PropertyCondition]::new(
        [System.Windows.Automation.AutomationElement]::NameProperty, $Name
    )
    $timeout = [Diagnostics.Stopwatch]::StartNew()
    do {
        $element = $Window.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $condition)
        if ($element -and $element.Current.ControlType -eq $ControlType -and
            -not $element.Current.IsOffscreen -and $element.Current.IsEnabled) {
            return $element
        }
        Start-Sleep -Milliseconds 10
    } while ($timeout.Elapsed.TotalSeconds -lt 10)
    throw "Folio did not expose a visible, enabled $Name control."
}

$workspace = (Resolve-Path "$PSScriptRoot/../..").Path
$binary = (Resolve-Path "$workspace/target/release/folio.exe").Path
$start = [Diagnostics.ProcessStartInfo]::new($binary)
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
# Keep the measured run away from the real user's Folio settings and session.
$stateFolder = Join-Path ([IO.Path]::GetTempPath()) ("folio-ui-" + [guid]::NewGuid())
$start.Environment['FOLIO_CONFIG_DIR'] = $stateFolder
$start.ArgumentList.Add((Resolve-Path "$workspace/crates/folio-core").Path)
$listItem = [System.Windows.Automation.ControlType]::ListItem
$timer = [Diagnostics.Stopwatch]::StartNew()
$process = [Diagnostics.Process]::Start($start)
try {
    do {
        Start-Sleep -Milliseconds 5
        $process.Refresh()
        if ($process.HasExited -or $timer.Elapsed.TotalSeconds -gt 10) {
            throw 'Folio failed to open a window.'
        }
    } until ($process.MainWindowHandle -ne 0)
    $window = [System.Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
    $null = Wait-FolioControl $window 'Cargo.toml' $listItem
    $firstRowMs = $timer.Elapsed.TotalMilliseconds

    $up = Wait-FolioControl $window 'Parent folder' ([System.Windows.Automation.ControlType]::Button)
    $invoke = $up.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
    $timer.Restart()
    $invoke.Invoke()
    $null = Wait-FolioControl $window 'folio-perf' $listItem
    $parentMs = $timer.Elapsed.TotalMilliseconds

    # Let startup and layout settle. Polling UI Automation here would wake the app.
    Start-Sleep -Seconds 5
    $process.Refresh()
    $initialCpu = $process.TotalProcessorTime.TotalSeconds
    $timer.Restart()
    Start-Sleep -Seconds $IdleSeconds
    $process.Refresh()
    $seconds = $timer.Elapsed.TotalSeconds
    if ($process.HasExited) { throw 'Folio exited during the idle check.' }
    $cpuSeconds = $process.TotalProcessorTime.TotalSeconds - $initialCpu
    [PSCustomObject]@{
        binarySha256 = (Get-FileHash -LiteralPath $binary).Hash
        launchToAccessibleRowMs = $firstRowMs
        parentToAccessibleRowMs = $parentMs
        idleSeconds = $seconds
        cpuSeconds = $cpuSeconds
        logicalProcessors = [Environment]::ProcessorCount
        percentOfMachineCpu = 100 * $cpuSeconds / $seconds / [Environment]::ProcessorCount
        privateBytes = $process.PrivateMemorySize64
        workingSetBytes = $process.WorkingSet64
    } | ConvertTo-Json
} finally {
    if (-not $process.HasExited) {
        $null = $process.CloseMainWindow()
        if (-not $process.WaitForExit(5000)) { throw 'Folio did not close normally.' }
    }
    $process.Dispose()
    Remove-Item -Recurse -Force $stateFolder -ErrorAction SilentlyContinue
}
