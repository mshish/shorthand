<#
.SYNOPSIS
  Records how fast Shorthand runs during a real meeting on this PC, and
  compares two recordings.

.DESCRIPTION
  Start it before a meeting. It waits for Shorthand to start transcribing,
  takes a reading every few seconds, stops by itself when the meeting's
  transcript is done, and prints a summary.

  Numbers only: no audio, no transcript text, no window titles, no computer
  name. Everything stays in one local folder and nothing is sent anywhere.
  docs/PERFORMANCE.md explains the numbers.

.EXAMPLE
  .\record-performance.ps1 -Label new
  Records the next meeting under the name "new".

.EXAMPLE
  .\record-performance.ps1 -Compare old,new
  Compares the recordings named "old" with those named "new".

.EXAMPLE
  .\record-performance.ps1 -PastMeetings
  Shows the meetings Shorthand's own log still holds. No recording needed, but
  no processor or memory figures.
#>
[CmdletBinding(DefaultParameterSetName = 'Record')]
param(
    # Name for this recording. Reuse a name to record the same setup again.
    [Parameter(ParameterSetName = 'Record')]
    [string]$Label = 'meeting',

    # Give up after this long, waiting included.
    [Parameter(ParameterSetName = 'Record')]
    [ValidateRange(0.1, 1440)]
    [double]$MaxMinutes = 300,

    # Seconds between processor and memory readings.
    [Parameter(ParameterSetName = 'Record')]
    [ValidateRange(1, 60)]
    [int]$IntervalSeconds = 5,

    # Two names to compare, the older build first.
    [Parameter(ParameterSetName = 'Compare', Mandatory = $true)]
    [string[]]$Compare,

    [Parameter(ParameterSetName = 'Past', Mandatory = $true)]
    [switch]$PastMeetings,

    # Where recordings go. Not Documents, which OneDrive may upload.
    [string]$OutDir,

    # Shorthand's log. Only needed for a portable install.
    [string]$LogPath,

    [string]$ProcessName = 'shorthand'
)

Set-StrictMode -Version 2.0
$Invariant = [Globalization.CultureInfo]::InvariantCulture
# Live text this many seconds behind counts as falling behind.
$BehindLimit = 3.0

# ---------------------------------------------------------------- the log ----

function ConvertTo-Number([string]$Text) {
    return [double]::Parse($Text, $Invariant)
}

# One log line as a reading, or nothing. Only numbers, the model id and the
# backend are ever taken from a line, so its text can't reach a recording.
function Read-PerfLine([string]$Line) {
    if ($Line -notmatch '^\[(\d{4}-\d\d-\d\d)\]\[(\d\d:\d\d:\d\d)\]\[[^\]]*\]\[[^\]]*\] (.*)$') { return }
    $time = [datetime]::SpecifyKind(
        [datetime]::ParseExact("$($Matches[1]) $($Matches[2])", 'yyyy-MM-dd HH:mm:ss', $Invariant), 'Utc')
    $message = $Matches[3]
    $entry = @{ Kind = ''; Time = $time }

    if ($message -match "^Live streaming transcription started \(model '([^']+)', backend '([\w.\- ]*)'\)") {
        $entry.Kind = 'started'; $entry.Model = $Matches[1]; $entry.Backend = $Matches[2]
    }
    elseif ($message -match "^Live long-form chunking started \(model '([^']+)'\)") {
        $entry.Kind = 'started'; $entry.Model = $Matches[1]; $entry.Backend = 'not live'
    }
    elseif ($message -match '^Live preview perf: ([\d.]+)s streamed audio, ([\d.]+)s model compute .*input_received=([\d.]+)s') {
        $entry.Kind = 'reading'
        $entry.Audio = ConvertTo-Number $Matches[1]
        $entry.Compute = ConvertTo-Number $Matches[2]
        $entry.Behind = [math]::Max(0.0, $entry.Audio - (ConvertTo-Number $Matches[3]))
    }
    elseif ($message -match '^Live preview finalized in ([\d.]+)s model compute for ([\d.]+)s streamed audio') {
        $entry.Kind = 'finalized'
        $entry.Compute = ConvertTo-Number $Matches[1]
        $entry.Audio = ConvertTo-Number $Matches[2]
    }
    elseif ($message -match '^Live transcription (could not be finalized|produced no text)') {
        $entry.Kind = 'fallback'
    }
    # The whole meeting is done. The batch path's own "completed in 1.23s for
    # 60.00s of audio" line comes just before this one.
    elseif ($message -match "^Transcription completed in ([\d.]+)(ns|ms|s|[^\d\s:]{1,2}s): '") {
        $scale = 0.0
        if ($Matches[2] -eq 's') { $scale = 1.0 } elseif ($Matches[2] -eq 'ms') { $scale = 0.001 }
        $entry.Kind = 'done'
        $entry.Seconds = $scale * (ConvertTo-Number $Matches[1])
    }
    elseif ($message -match '^(Transcription operation cancelled|Operation cancellation completed)') {
        $entry.Kind = 'cancelled'
    }
    else { return }
    return $entry
}

function New-LogReader([string]$Path, [switch]$FromStart) {
    $offset = [long]0
    if (-not $FromStart -and (Test-Path -LiteralPath $Path)) {
        $offset = (Get-Item -LiteralPath $Path).Length
    }
    return @{ Path = $Path; Offset = $offset }
}

# The complete lines added since the last call. The file is opened only for
# the read and shared for deletion, because Shorthand renames its log and
# starts a new one whenever it passes 500 KB.
function Read-NewLogLines($Reader) {
    $lines = @()
    try {
        $share = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
        $stream = New-Object IO.FileStream($Reader.Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, $share)
    }
    catch [IO.IOException], [UnauthorizedAccessException] { $Reader.Offset = [long]0; return , $lines }
    try {
        if ($stream.Length -lt $Reader.Offset) { $Reader.Offset = [long]0 }
        [void]$stream.Seek($Reader.Offset, [IO.SeekOrigin]::Begin)
        $buffer = New-Object byte[] ([int]($stream.Length - $Reader.Offset))
        $count = 0
        while ($count -lt $buffer.Length) {
            $read = $stream.Read($buffer, $count, $buffer.Length - $count)
            if ($read -le 0) { break }
            $count += $read
        }
    }
    finally { $stream.Dispose() }
    $end = -1
    if ($count -gt 0) { $end = [Array]::LastIndexOf($buffer, [byte]10, $count - 1) }
    if ($end -lt 0) { return , $lines }
    $Reader.Offset += $end + 1
    $lines = [Text.Encoding]::UTF8.GetString($buffer, 0, $end) -split "`r?`n"
    return , $lines
}

# --------------------------------------------------------------- a meeting ----

function New-Meeting {
    return @{
        Model = ''; Backend = ''; Started = $null; Last = $null
        Lanes = 0; Behind = @(); Finalized = @(); LastReading = $null
        FellBack = $false; Wait = $null; Done = $false; Cancelled = $false
        NewBehind = $null
    }
}

function Test-Active($Meeting) {
    return ($Meeting.Lanes -gt 0) -or ($null -ne $Meeting.LastReading)
}

# Whether a line starts another meeting, because this one ended without saying
# so. The other side of the same meeting starts within a minute, at most one
# model load later.
function Test-NextMeeting($Meeting, $Entry) {
    if ($Entry.Kind -ne 'started' -or -not (Test-Active $Meeting)) { return $false }
    return $Meeting.Finalized.Count -gt 0 -or $Meeting.Lanes -ge 2 -or
        ($Entry.Time - $Meeting.Started).TotalSeconds -gt 60
}

function Add-PerfEvent($Meeting, $Entry) {
    if ($null -eq $Meeting.Started) { $Meeting.Started = $Entry.Time }
    $Meeting.Last = $Entry.Time
    switch ($Entry.Kind) {
        'started' { $Meeting.Lanes++; $Meeting.Model = $Entry.Model; $Meeting.Backend = $Entry.Backend }
        'reading' {
            $Meeting.Behind += $Entry.Behind
            $Meeting.LastReading = $Entry
            if ($null -eq $Meeting.NewBehind -or $Entry.Behind -gt $Meeting.NewBehind) {
                $Meeting.NewBehind = $Entry.Behind
            }
        }
        'finalized' { $Meeting.Finalized += $Entry }
        'fallback' { $Meeting.FellBack = $true }
        'done' { $Meeting.Wait = $Entry.Seconds; $Meeting.Done = $true }
        'cancelled' { $Meeting.Cancelled = $true; $Meeting.Done = $true }
    }
}

function Get-Percentile([double[]]$Values, [double]$Percent) {
    if ($null -eq $Values -or $Values.Count -eq 0) { return $null }
    $sorted = @($Values | Sort-Object)
    $index = [math]::Ceiling($Percent / 100.0 * $sorted.Count) - 1
    return $sorted[[int][math]::Max(0, $index)]
}

function Get-Rounded($Value, [int]$Digits = 2) {
    if ($null -eq $Value) { return $null }
    return [math]::Round([double]$Value, $Digits)
}

function Get-Average([double[]]$Values) {
    if ($null -eq $Values -or $Values.Count -eq 0) { return $null }
    return ($Values | Measure-Object -Average).Average
}

function Get-Maximum([double[]]$Values) {
    if ($null -eq $Values -or $Values.Count -eq 0) { return $null }
    return ($Values | Measure-Object -Maximum).Maximum
}

# The live-text half of a summary, from log events alone.
function Get-LiveSummary($Meeting) {
    $audio = 0.0; $compute = 0.0
    $totals = @($Meeting.Finalized)
    # Stopped before the end: the last reading stands in for the totals.
    if ($totals.Count -eq 0 -and $null -ne $Meeting.LastReading) { $totals = @($Meeting.LastReading) }
    foreach ($total in $totals) { $audio += $total.Audio; $compute += $total.Compute }
    $speed = $null
    if ($compute -gt 0) { $speed = $audio / $compute }
    $behind = [double[]]@($Meeting.Behind)
    $late = $null
    if ($behind.Count -gt 0) {
        $late = 100.0 * @($behind | Where-Object { $_ -gt $BehindLimit }).Count / $behind.Count
    }
    return [ordered]@{
        model = $Meeting.Model
        backend = $Meeting.Backend
        sides = $Meeting.Lanes
        speech_seconds = Get-Rounded $audio 1
        speed_times_real_time = Get-Rounded $speed 2
        behind_typical_seconds = Get-Rounded (Get-Percentile $behind 50) 2
        behind_worst_seconds = Get-Rounded (Get-Maximum $behind) 2
        behind_over_limit_percent = Get-Rounded $late 1
        behind_readings = $behind.Count
        wait_after_stop_seconds = Get-Rounded $Meeting.Wait 2
        fell_back_to_batch = $Meeting.FellBack
    }
}

# Splits a whole log into meetings.
function Get-PastMeetings([string[]]$Lines) {
    $meetings = @()
    $current = New-Meeting
    foreach ($line in $Lines) {
        $entry = Read-PerfLine $line
        if ($null -eq $entry) { continue }
        if (Test-NextMeeting $current $entry) { $meetings += , $current; $current = New-Meeting }
        if (-not (Test-Active $current) -and $entry.Kind -notin 'started', 'reading') { continue }
        Add-PerfEvent $current $entry
        if ($current.Done) { $meetings += , $current; $current = New-Meeting }
    }
    if (Test-Active $current) { $meetings += , $current }
    return , $meetings
}

# --------------------------------------------------- processor and memory ----

function Get-ProcessTable {
    return @(Get-CimInstance -ClassName Win32_Process -Property ProcessId, ParentProcessId, Name, CommandLine,
        CreationDate, KernelModeTime, UserModeTime, PrivatePageCount, ExecutablePath -ErrorAction Stop)
}

# Which part of Shorthand each process is:
#   engine  the transcription workers, one per side of a meeting
#   app     Shorthand itself
#   window  the WebView2 processes that draw its windows
#   helper  anything else it started, such as the agent that writes the notes
function Get-ShorthandParts([object[]]$Table, [string]$Name) {
    $byId = @{}; $parts = @{}
    foreach ($process in $Table) { $byId[[int]$process.ProcessId] = $process }
    foreach ($process in $Table) {
        if ($process.Name -eq "$Name.exe") {
            $parts[[int]$process.ProcessId] = 'app'
            if ("$($process.CommandLine)" -match '--transcribe-worker') { $parts[[int]$process.ProcessId] = 'engine' }
        }
    }
    foreach ($process in $Table) {
        $id = [int]$process.ProcessId
        if ($parts.ContainsKey($id)) { continue }
        $child = $process
        for ($depth = 0; $depth -lt 12; $depth++) {
            $parent = $byId[[int]$child.ParentProcessId]
            # Windows reuses process ids, so a parent has to be older.
            if ($null -eq $parent -or $parent.ProcessId -eq $child.ProcessId -or
                $parent.CreationDate -gt $child.CreationDate) { break }
            if ($parent.Name -eq "$Name.exe") {
                $parts[$id] = 'helper'
                if ($process.Name -eq 'msedgewebview2.exe') { $parts[$id] = 'window' }
                break
            }
            $child = $parent
        }
    }
    return $parts
}

# Processor time each process used between two tables, as cores in use.
function Get-CoresUsed([object[]]$Before, [object[]]$After, $Parts, [double]$Seconds, [int]$Self) {
    $used = @{ engine = 0.0; app = 0.0; window = 0.0; helper = 0.0; other = 0.0 }
    $earlier = @{}
    foreach ($process in $Before) { $earlier[[int]$process.ProcessId] = $process }
    foreach ($process in $After) {
        $id = [int]$process.ProcessId
        if ($id -eq 0 -or $id -eq $Self) { continue }  # 0 is the idle process
        $ticks = [double]$process.KernelModeTime + [double]$process.UserModeTime
        $old = $earlier[$id]
        if ($null -ne $old -and $old.CreationDate -eq $process.CreationDate) {
            $ticks -= [double]$old.KernelModeTime + [double]$old.UserModeTime
        }
        $part = 'other'
        if ($Parts.ContainsKey($id)) { $part = $Parts[$id] }
        $used[$part] += [math]::Max(0.0, $ticks) / 1e7 / $Seconds
    }
    return $used
}

function Get-MemoryUsed([object[]]$Table, $Parts) {
    $used = @{ engine = 0.0; app = 0.0; window = 0.0; helper = 0.0 }
    foreach ($process in $Table) {
        $id = [int]$process.ProcessId
        if ($Parts.ContainsKey($id)) { $used[$Parts[$id]] += [double]$process.PrivatePageCount / 1MB }
    }
    return $used
}

# Graphics card counters, or nothing where Windows has none. The names are
# English, so on a Windows in another language these columns stay empty.
function Get-GpuCounters {
    try {
        $engine = (New-Object Diagnostics.PerformanceCounterCategory('GPU Engine')).ReadCategory()
        $memory = (New-Object Diagnostics.PerformanceCounterCategory('GPU Process Memory')).ReadCategory()
        return @{ Engine = $engine['Utilization Percentage']; Memory = $memory['Dedicated Usage'] }
    }
    catch { return $null }
}

function Get-InstanceProcessId([string]$Instance) {
    if ($Instance -match '^pid_(\d+)_') { return [int]$Matches[1] }
    return -1
}

# The busiest graphics engine, as Task Manager shows it, and dedicated memory.
function Get-GpuUsed($Before, $After, $Parts) {
    if ($null -eq $After -or $null -eq $After.Memory -or $null -eq $After.Engine) { return $null }
    $megabytes = 0.0
    foreach ($name in $After.Memory.Keys) {
        if ($Parts.ContainsKey((Get-InstanceProcessId $name))) { $megabytes += $After.Memory[$name].RawValue / 1MB }
    }
    $percent = $null
    if ($null -ne $Before -and $null -ne $Before.Engine) {
        $engines = @{}
        foreach ($name in $After.Engine.Keys) {
            if (-not $Parts.ContainsKey((Get-InstanceProcessId $name)) -or -not $Before.Engine.Contains($name)) { continue }
            $key = $name -replace '^pid_\d+_', ''
            $value = [Diagnostics.CounterSample]::Calculate($Before.Engine[$name].Sample, $After.Engine[$name].Sample)
            if (-not $engines.ContainsKey($key)) { $engines[$key] = 0.0 }
            $engines[$key] += $value
        }
        $percent = [math]::Min(100.0, [double](Get-Maximum ([double[]]@(@(0.0) + @($engines.Values)))))
    }
    return @{ Percent = $percent; Megabytes = $megabytes }
}

# Not Get-FileHash: Windows PowerShell started from PowerShell 7 inherits its
# module path and can't load that command.
function Get-ShortHash([string]$Path) {
    $sha = [Security.Cryptography.SHA256]::Create()
    $stream = [IO.File]::OpenRead($Path)
    try { return [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '').Substring(0, 12).ToLowerInvariant() }
    finally { $stream.Dispose(); $sha.Dispose() }
}

# What the recording ran on. Every part is optional: a detail that can't be
# read stays empty and never ends a recording.
function Get-Setup([object[]]$Table, [string]$Name) {
    $setup = [ordered]@{ app_version = ''; app_file = ''; processor = ''; processor_threads = 0; graphics = ''; on_battery = $null }
    $setup.processor_threads = [Environment]::ProcessorCount
    try {
        $setup.processor = "$(@(Get-CimInstance Win32_Processor -Property Name)[0].Name)".Trim()
        $setup.graphics = (@(Get-CimInstance Win32_VideoController -Property Name) | ForEach-Object { $_.Name }) -join ', '
        $battery = @(Get-CimInstance Win32_Battery -Property BatteryStatus -ErrorAction SilentlyContinue)
        if ($battery.Count -gt 0) { $setup.on_battery = ($battery[0].BatteryStatus -eq 1) }
    }
    catch { Write-Verbose "Could not read this PC's details: $_" }
    try {
        $app = @($Table | Where-Object { $_.Name -eq "$Name.exe" -and $_.ExecutablePath })
        if ($app.Count -gt 0) {
            $file = Get-Item -LiteralPath $app[0].ExecutablePath
            $setup.app_version = "$($file.VersionInfo.FileVersion)"
            # Two test builds can share a version, so the file tells them apart.
            $setup.app_file = Get-ShortHash $file.FullName
        }
    }
    catch { Write-Verbose "Could not identify this build: $_" }
    return $setup
}

# ----------------------------------------------------------------- output ----

$CsvColumns = 'seconds', 'behind_seconds', 'cores_engine', 'cores_app', 'cores_window', 'cores_helper', 'cores_other',
    'memory_engine_mb', 'memory_app_mb', 'memory_window_mb', 'memory_helper_mb', 'gpu_percent', 'gpu_memory_mb'

function Format-CsvRow($Row) {
    $cells = foreach ($column in $CsvColumns) {
        if ($null -eq $Row[$column]) { '' } else { ([double]$Row[$column]).ToString('0.##', $Invariant) }
    }
    return $cells -join ','
}

function Get-Column($Rows, [string[]]$Columns) {
    $values = foreach ($row in $Rows) {
        $sum = 0.0; $seen = $false
        foreach ($column in $Columns) { if ($null -ne $row[$column]) { $sum += $row[$column]; $seen = $true } }
        if ($seen) { $sum }
    }
    return , [double[]]@($values)
}

# Helpers are left out of Shorthand's own figures: which agent writes the
# notes says nothing about how fast a build is.
function Get-Summary($Meeting, $Rows, $Setup, [string]$Name) {
    $cores = Get-Column $Rows 'cores_engine', 'cores_app', 'cores_window'
    $memory = Get-Column $Rows 'memory_engine_mb', 'memory_app_mb', 'memory_window_mb'
    $summary = [ordered]@{ label = $Name; recorded = ''; complete = $Meeting.Done; cancelled = $Meeting.Cancelled }
    if ($null -ne $Meeting.Started) {
        $summary.recorded = $Meeting.Started.ToLocalTime().ToString('yyyy-MM-dd HH:mm', $Invariant)
        $summary.minutes = Get-Rounded (($Meeting.Last - $Meeting.Started).TotalMinutes) 1
    }
    $live = Get-LiveSummary $Meeting
    foreach ($key in $live.Keys) { $summary[$key] = $live[$key] }
    $summary.cores_average = Get-Rounded (Get-Average $cores) 2
    $summary.cores_busiest = Get-Rounded (Get-Percentile $cores 95) 2
    $summary.cores_engine_average = Get-Rounded (Get-Average (Get-Column $Rows 'cores_engine')) 2
    $summary.cores_other_programs_average = Get-Rounded (Get-Average (Get-Column $Rows 'cores_other', 'cores_helper')) 2
    $summary.memory_peak_mb = Get-Rounded (Get-Maximum $memory) 0
    $summary.memory_average_mb = Get-Rounded (Get-Average $memory) 0
    $summary.gpu_average_percent = Get-Rounded (Get-Average (Get-Column $Rows 'gpu_percent')) 1
    $summary.gpu_memory_peak_mb = Get-Rounded (Get-Maximum (Get-Column $Rows 'gpu_memory_mb')) 0
    foreach ($key in $Setup.Keys) { $summary[$key] = $Setup[$key] }
    return $summary
}

function Format-Value($Value, [string]$Unit) {
    if ($null -eq $Value -or "$Value" -eq '') { return '-' }
    if ($Value -is [bool]) { if ($Value) { return 'yes' } else { return 'no' } }
    if ($Value -is [string]) { return $Value }
    return ([double]$Value).ToString('0.##', $Invariant) + $Unit
}

$Metrics = @(
    @('Live text behind, typical', 'behind_typical_seconds', ' s'),
    @('Live text behind, worst', 'behind_worst_seconds', ' s'),
    @("Readings over $BehindLimit s behind", 'behind_over_limit_percent', '%'),
    @('Speed (times real time)', 'speed_times_real_time', 'x'),
    @('Wait after stopping', 'wait_after_stop_seconds', ' s'),
    @('Processor cores used, average', 'cores_average', ''),
    @('Processor cores used, busiest', 'cores_busiest', ''),
    @('Memory, peak', 'memory_peak_mb', ' MB'),
    @('Graphics card use, average', 'gpu_average_percent', '%'),
    @('Graphics card memory, peak', 'gpu_memory_peak_mb', ' MB'),
    @('Speech transcribed', 'speech_seconds', ' s'),
    @('Other programs, cores used', 'cores_other_programs_average', '')
)

function Get-SummaryText($Summary) {
    $lines = @("$($Summary.label), $($Summary.recorded): $($Summary.model) on $($Summary.backend)")
    foreach ($metric in $Metrics) {
        $lines += '  {0,-34}{1}' -f $metric[0], (Format-Value $Summary[$metric[1]] $metric[2])
    }
    if ($Summary.cancelled) { $lines += '  Note: this meeting was cancelled.' }
    elseif (-not $Summary.complete) { $lines += '  Note: recording ended before the transcript was done, so the totals are partial.' }
    if ($Summary.fell_back_to_batch) { $lines += '  Note: live transcription failed or heard nothing on one side.' }
    if ($Summary.behind_readings -eq 0) {
        $lines += '  Note: no live readings. Check that the model transcribes live and that Log Level is Debug.'
    }
    if ($Summary['on_battery']) { $lines += '  Note: on battery, which slows many laptops down.' }
    if ($Summary.cores_other_programs_average -gt 1) { $lines += '  Note: other programs were busy, so treat this as a rough figure.' }
    return $lines
}

function Get-Recordings([string]$Folder, [string]$Name) {
    $found = @()
    foreach ($file in @(Get-ChildItem -LiteralPath $Folder -Filter '*.json' -ErrorAction SilentlyContinue | Sort-Object Name)) {
        $data = [IO.File]::ReadAllText($file.FullName) | ConvertFrom-Json
        if ($data.label -eq $Name) { $found += $data }
    }
    return , $found
}

function Get-Field($Data, [string]$Field) {
    $property = $Data.PSObject.Properties[$Field]
    if ($null -eq $property) { return $null }
    return $property.Value
}

# The middle value over several recordings, so one odd meeting counts less.
function Get-Middle($Recordings, [string]$Field) {
    $values = @($Recordings | ForEach-Object { Get-Field $_ $Field } | Where-Object { $null -ne $_ } | Sort-Object)
    if ($values.Count -eq 0) { return $null }
    $half = [int][math]::Floor($values.Count / 2)
    if ($values.Count % 2) { return [double]$values[$half] }
    return ([double]$values[$half - 1] + [double]$values[$half]) / 2
}

function Get-ComparisonText($Old, $New, [string]$OldName, [string]$NewName) {
    $lines = @('{0,-34}{1,14}{2,14}{3,10}' -f '', $OldName, $NewName, 'change')
    foreach ($metric in $Metrics) {
        $before = Get-Middle $Old $metric[1]; $after = Get-Middle $New $metric[1]
        $change = '-'
        if ($null -ne $before -and $null -ne $after -and $before -ne 0) {
            $change = (100.0 * ($after - $before) / $before).ToString('+0;-0;0', $Invariant) + '%'
        }
        $lines += '{0,-34}{1,14}{2,14}{3,10}' -f $metric[0], (Format-Value $before $metric[2]), (Format-Value $after $metric[2]), $change
    }
    $lines += '{0,-34}{1,14}{2,14}' -f 'Recordings', @($Old).Count, @($New).Count

    $all = @($Old) + @($New)
    foreach ($check in @(@('model', 'different models'), @('backend', 'different backends (processor or graphics card)'),
            @('sides', 'a different number of sides'), @('on_battery', 'battery power for only some'))) {
        $values = @($all | ForEach-Object { "$(Get-Field $_ $check[0])" } | Sort-Object -Unique)
        if ($values.Count -gt 1) { $lines += "Not a like for like comparison: the recordings used $($check[1])." }
    }
    if (@($all | Where-Object { -not (Get-Field $_ 'complete') }).Count -gt 0) {
        $lines += 'Some recordings ended before the transcript was done, so their totals are partial.'
    }
    if ((Get-Maximum ([double[]]@($all | ForEach-Object { Get-Field $_ 'cores_other_programs_average' } | Where-Object { $null -ne $_ }))) -gt 1) {
        $lines += 'Other programs were busy during some recordings, so treat this as a rough comparison.'
    }
    return $lines
}

# --------------------------------------------------------------- commands ----

function Invoke-Record {
    # The label becomes part of a file name.
    if ($Label -notmatch '^[\w\-. ]{1,40}$') { throw 'Use letters, digits, spaces, dots and dashes for -Label, 40 at most.' }
    if (-not (Test-Path -LiteralPath $LogPath)) { throw "Shorthand's log is not at $LogPath. For a portable install, pass -LogPath." }
    [void](New-Item -ItemType Directory -Force -Path $OutDir)
    $base = Join-Path $OutDir ('{0}-{1}' -f (Get-Date).ToString('yyyyMMdd-HHmmss', $Invariant), ($Label -replace ' ', '_'))

    $reader = New-LogReader $LogPath
    $meeting = New-Meeting
    $rows = New-Object Collections.ArrayList
    $setup = [ordered]@{}
    $table = $null; $gpu = $null; $tableAt = 0.0; $next = 0.0; $quietSince = $null
    $clock = [Diagnostics.Stopwatch]::StartNew()
    Write-Host "Ready. Start your meeting in Shorthand. This stops by itself when the transcript is done, or press Ctrl+C."

    try {
        while ($clock.Elapsed.TotalMinutes -lt $MaxMinutes) {
            foreach ($line in (Read-NewLogLines $reader)) {
                $entry = Read-PerfLine $line
                if ($null -eq $entry) { continue }
                # The tail of a meeting that ended before this one.
                if (-not (Test-Active $meeting) -and $entry.Kind -notin 'started', 'reading') { continue }
                if (-not (Test-Active $meeting)) { Write-Host 'Recording.' }
                if (Test-NextMeeting $meeting $entry) { $meeting.Done = $true; break }
                Add-PerfEvent $meeting $entry
                if ($meeting.Done) { break }
            }

            $now = $clock.Elapsed.TotalSeconds
            if ((Test-Active $meeting) -and ($now -ge $next -or $meeting.Done)) {
                # Timed right at the reading: the first graphics counters can
                # take a second, which would inflate the cores in use.
                $newTable = Get-ProcessTable
                $newAt = $clock.Elapsed.TotalSeconds
                $newGpu = Get-GpuCounters
                $parts = Get-ShorthandParts $newTable $ProcessName
                if ($null -eq $table) {
                    $setup = Get-Setup $newTable $ProcessName
                    [IO.File]::WriteAllText("$base.csv", ($CsvColumns -join ',') + "`r`n")
                    $startAt = $newAt
                }
                # A last interval shorter than a second would be mostly noise.
                elseif ($newAt - $tableAt -ge 1) {
                    $cores = Get-CoresUsed $table $newTable $parts ($newAt - $tableAt) $PID
                    $memory = Get-MemoryUsed $newTable $parts
                    $graphics = Get-GpuUsed $gpu $newGpu $parts
                    $row = @{ seconds = $newAt - $startAt; behind_seconds = $meeting.NewBehind; gpu_percent = $null; gpu_memory_mb = $null }
                    foreach ($part in $cores.Keys) { $row["cores_$part"] = $cores[$part] }
                    foreach ($part in $memory.Keys) { $row["memory_${part}_mb"] = $memory[$part] }
                    if ($null -ne $graphics) { $row.gpu_percent = $graphics.Percent; $row.gpu_memory_mb = $graphics.Megabytes }
                    $meeting.NewBehind = $null
                    [void]$rows.Add($row)
                    [IO.File]::AppendAllText("$base.csv", (Format-CsvRow $row) + "`r`n")
                }
                $table = $newTable; $gpu = $newGpu; $tableAt = $newAt
                $next = $now + $IntervalSeconds
                if ($parts.Count -eq 0) { Write-Host 'Shorthand has closed.'; break }
            }
            if ($meeting.Done) { break }
            Start-Sleep -Milliseconds 500
        }
    }
    finally {
        # Also runs on Ctrl+C.
        if (Test-Active $meeting) {
            $summary = Get-Summary $meeting $rows $setup $Label
            [IO.File]::WriteAllText("$base.json", (ConvertTo-Json $summary))
            Get-SummaryText $summary | ForEach-Object { Write-Host $_ }
            Write-Host "Saved to $base.json and .csv"
        }
        else { Write-Host 'No meeting was recorded.' }
    }
}

function Invoke-Compare {
    # -File passes "old,new" as one string.
    $names = @($Compare | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    if ($names.Count -ne 2) { throw 'Give -Compare two names, such as: -Compare old,new' }
    $old = Get-Recordings $OutDir $names[0]
    $new = Get-Recordings $OutDir $names[1]
    if ($old.Count -eq 0) { throw "No recordings named '$($names[0])' in $OutDir." }
    if ($new.Count -eq 0) { throw "No recordings named '$($names[1])' in $OutDir." }
    Get-ComparisonText $old $new $names[0] $names[1]
}

function Invoke-PastMeetings {
    if (-not (Test-Path -LiteralPath $LogPath)) { throw "Shorthand's log is not at $LogPath. For a portable install, pass -LogPath." }
    $meetings = Get-PastMeetings (Read-NewLogLines (New-LogReader $LogPath -FromStart))
    if ($meetings.Count -eq 0) { 'The log holds no live transcription yet.'; return }
    foreach ($meeting in $meetings) {
        $live = Get-LiveSummary $meeting
        '{0}  {1} on {2}: {3} s of speech at {4}, behind {5} typically and {6} at worst, {7} wait after stopping' -f `
            $meeting.Started.ToLocalTime().ToString('yyyy-MM-dd HH:mm', $Invariant), $live.model, $live.backend,
            (Format-Value $live.speech_seconds ''), (Format-Value $live.speed_times_real_time 'x'),
            (Format-Value $live.behind_typical_seconds ' s'), (Format-Value $live.behind_worst_seconds ' s'),
            (Format-Value $live.wait_after_stop_seconds ' s')
    }
}

# Dot-sourcing loads the functions for the tests and runs nothing.
if ($MyInvocation.InvocationName -eq '.') { return }

$ErrorActionPreference = 'Stop'
if (-not $OutDir -or -not $LogPath) {
    if (-not $env:LOCALAPPDATA) { throw 'This records Shorthand on Windows. Pass -OutDir and -LogPath elsewhere.' }
    if (-not $OutDir) { $OutDir = Join-Path $env:LOCALAPPDATA 'ShorthandPerformance' }
    if (-not $LogPath) { $LogPath = Join-Path $env:LOCALAPPDATA 'com.mshish.shorthand\logs\handy.log' }
}

switch ($PSCmdlet.ParameterSetName) {
    'Record' { Invoke-Record }
    'Compare' { Invoke-Compare }
    'Past' { Invoke-PastMeetings }
}
