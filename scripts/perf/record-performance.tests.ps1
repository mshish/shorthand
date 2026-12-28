# Tests for record-performance.ps1. No test framework, so it runs in Windows
# PowerShell 5.1 and in PowerShell 7 alike:
#   powershell -ExecutionPolicy Bypass -File scripts\perf\record-performance.tests.ps1
# On Windows it also records a stand-in for Shorthand from start to finish.
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
$script = Join-Path $PSScriptRoot 'record-performance.ps1'
. $script

$failures = 0
function Assert-Equal($Expected, $Actual, [string]$What) {
    if ("$Expected" -ceq "$Actual") { Write-Host "ok    $What" }
    else { Write-Host "FAIL  $What`: expected '$Expected', got '$Actual'"; $script:failures++ }
}
function Assert-True($Value, [string]$What) { Assert-Equal $true ([bool]$Value) $What }

$folder = Join-Path ([IO.Path]::GetTempPath()) ("shorthand-perf-" + [guid]::NewGuid().ToString('N'))
[void](New-Item -ItemType Directory -Path $folder)

function Get-Line([string]$Time, [string]$Message) {
    return "[2026-12-24][$Time][shorthand_app_lib::managers::transcription][DEBUG] $Message"
}
function Get-Reading([string]$Time, [double]$Audio, [double]$Compute, [double]$Received) {
    $format = 'Live preview perf: {0:0.00}s streamed audio, {1:0.00}s model compute (2.00x real-time), ' +
        'input_received={2:0.00}s, committed_audio=1.00s, buffered=0ms, revision=3, 4 frames fed, 5 updates emitted'
    return Get-Line $Time ([string]::Format([Globalization.CultureInfo]::InvariantCulture, $format, $Audio, $Compute, $Received))
}
$started = "Live streaming transcription started (model 'parakeet-unified-en-0.6b', backend 'Vulkan')"
$final = 'Live preview finalized in {0}s model compute for {1}s streamed audio (3.00x real-time): input_received=60.00s, ' +
    'committed_audio=60.00s, buffered=0ms, revision=9, 9 frames fed, 9 updates emitted, 700 chars'
$log = @(
    (Get-Line '15:00:00' $started),
    (Get-Line '15:00:02' $started),
    (Get-Reading '15:00:05' 5 2 4.5),
    (Get-Reading '15:00:06' 4 1 4),
    (Get-Line '15:00:07' 'the secret merger is on Friday'),
    'a second line of some message: secret',
    (Get-Reading '15:00:10' 10 4 6),
    (Get-Line '15:01:00' ($final -f '20.00', '60.00')),
    (Get-Line '15:01:01' ($final -f '10.00', '30.00')),
    (Get-Line '15:01:01' "Transcription completed in 850.5ms: 'the secret merger is on Friday'"),
    (Get-Line '15:20:00' $started),
    (Get-Reading '15:20:05' 5 2 5)
)

# --- reading the log ---
$reading = Read-PerfLine (Get-Reading '15:00:05' 5 2 4.5)
Assert-Equal 'reading' $reading.Kind 'a live reading is recognised'
Assert-Equal 0.5 $reading.Behind 'behind is the audio not yet handed to the model'
Assert-Equal 15 $reading.Time.Hour 'log times are read as UTC'
Assert-Equal 'Vulkan' (Read-PerfLine $log[0]).Backend 'the backend is read'
Assert-Equal $null (Read-PerfLine $log[4]) 'other lines are ignored'
Assert-Equal 0.8505 (Read-PerfLine $log[9]).Seconds 'milliseconds are converted'
Assert-Equal 1.25 (Read-PerfLine (Get-Line '15:00:00' "Transcription completed in 1.25s: '[REDACTED]'")).Seconds 'seconds are read'
Assert-Equal 0 (Read-PerfLine (Get-Line '15:00:00' "Transcription completed in 90.1$([char]0xb5)s: ''")).Seconds 'microseconds count as nothing'
Assert-Equal $null (Read-PerfLine (Get-Line '15:00:00' 'Transcription completed in 1.25s for 60.00s of audio (48.00x real-time)')) 'the batch line does not end a meeting'
Assert-Equal 'cancelled' (Read-PerfLine (Get-Line '15:00:00' 'Operation cancellation completed - returned to idle state')).Kind 'a cancel is recognised'

$meetings = Get-PastMeetings $log
Assert-Equal 2 $meetings.Count 'two sides make one meeting, and the next is separate'
$live = Get-LiveSummary $meetings[0]
Assert-Equal 2 $live.sides 'both sides are counted'
Assert-Equal 3 $live.speed_times_real_time 'speed comes from the totals of both sides'
Assert-Equal 4 $live.behind_worst_seconds 'worst delay'
Assert-Equal 0.5 $live.behind_typical_seconds 'typical delay'
Assert-Equal 33.3 $live.behind_over_limit_percent 'share of late readings'
Assert-Equal 0.85 $live.wait_after_stop_seconds 'wait after stopping'
Assert-Equal 2.5 (Get-LiveSummary $meetings[1]).speed_times_real_time 'an unfinished meeting uses its last reading'
Assert-Equal 0 (Get-PastMeetings @()).Count 'an empty log holds no meetings'

# --- following a log that Shorthand is writing and restarting ---
$path = Join-Path $folder 'handy.log'
[IO.File]::WriteAllText($path, "old line`n")
$reader = New-LogReader $path
Assert-Equal 0 (Read-NewLogLines $reader).Count 'what was there before is skipped'
[IO.File]::AppendAllText($path, "one`r`ntwo`nhal")
Assert-Equal 'one|two' ((Read-NewLogLines $reader) -join '|') 'only complete lines are returned'
[IO.File]::AppendAllText($path, "f`n")
Assert-Equal 'half' ((Read-NewLogLines $reader) -join '|') 'a split line is returned whole'
[IO.File]::Delete($path)
Assert-Equal 0 (Read-NewLogLines $reader).Count 'a missing log is not an error'
[IO.File]::WriteAllText($path, "fresh`n")
Assert-Equal 'fresh' ((Read-NewLogLines $reader) -join '|') 'a restarted log is read from its start'

# --- processes ---
$t0 = [datetime]'2026-12-24T10:00:00'
function New-Process([int]$Id, [int]$Parent, [string]$Name, [double]$CpuSeconds, [double]$Mb, [string]$Command = '', $Created = $t0) {
    return [pscustomobject]@{ ProcessId = $Id; ParentProcessId = $Parent; Name = $Name; CommandLine = $Command; CreationDate = $Created
        KernelModeTime = 0; UserModeTime = $CpuSeconds * 1e7; PrivatePageCount = $Mb * 1MB; ExecutablePath = $null }
}
$before = @(
    (New-Process 0 0 'System Idle Process' 100 0),
    (New-Process 10 1 'shorthand.exe' 5 100),
    (New-Process 11 10 'shorthand.exe' 50 1000 'shorthand.exe --transcribe-worker'),
    (New-Process 12 10 'msedgewebview2.exe' 1 200),
    (New-Process 13 12 'msedgewebview2.exe' 1 50),
    (New-Process 14 10 'node.exe' 0 80),
    (New-Process 20 1 'cargo.exe' 10 500),
    (New-Process 21 10 'older.exe' 0 5 '' $t0.AddHours(-1)),
    (New-Process 99 1 'powershell.exe' 0 60)
)
$after = @(
    (New-Process 0 0 'System Idle Process' 200 0),
    (New-Process 10 1 'shorthand.exe' 6 110),
    (New-Process 11 10 'shorthand.exe' 60 1100 'shorthand.exe --transcribe-worker'),
    (New-Process 12 10 'msedgewebview2.exe' 1 200),
    (New-Process 13 12 'msedgewebview2.exe' 2 50),
    (New-Process 14 10 'node.exe' 5 80),
    (New-Process 20 1 'cargo.exe' 5 500 '' $t0.AddMinutes(1)),
    (New-Process 21 10 'older.exe' 0 5 '' $t0.AddHours(-1)),
    (New-Process 99 1 'powershell.exe' 9 60)
)
$parts = Get-ShorthandParts $after 'shorthand'
Assert-Equal 'engine' $parts[11] 'a worker is the engine'
Assert-Equal 'window' $parts[13] 'a nested WebView2 process is the window'
Assert-Equal 'helper' $parts[14] 'other children are helpers'
Assert-True (-not $parts.ContainsKey(21)) 'a reused parent id does not adopt an older process'
$cores = Get-CoresUsed $before $after $parts 5 99
Assert-Equal 2 $cores.engine 'engine cores in use'
Assert-Equal 0.2 $cores.app 'app cores in use'
Assert-Equal 0.2 $cores.window 'window cores in use'
Assert-Equal 1 $cores.helper 'helper cores in use'
Assert-Equal 1 $cores.other 'a reused process id counts from zero, and idle and this recorder are left out'
Assert-Equal 1100 (Get-MemoryUsed $after $parts).engine 'engine memory'
Assert-Equal 1234 (Get-InstanceProcessId 'pid_1234_luid_0x0_0x1_phys_0_eng_3_engtype_Compute_0') 'graphics counters name their process'

$file = Join-Path $folder 'abc.txt'
[IO.File]::WriteAllText($file, 'abc')
Assert-Equal 'ba7816bf8f01' (Get-ShortHash $file) 'a build is identified by the start of its SHA-256'
$gone = [pscustomobject]@{ Name = 'shorthand.exe'; ExecutablePath = (Join-Path $folder 'gone.exe') }
Assert-Equal '' (Get-Setup @($gone) 'shorthand').app_file 'a build that cannot be read is left blank'

# --- summaries and comparisons ---
$rows = @(
    @{ cores_engine = 2.0; cores_app = 0.2; cores_window = 0.2; cores_helper = 0.0; cores_other = 0.5; memory_engine_mb = 1100; memory_app_mb = 100; memory_window_mb = 200; gpu_percent = $null; gpu_memory_mb = $null },
    @{ cores_engine = 4.0; cores_app = 0.2; cores_window = 0.2; cores_helper = 0.0; cores_other = 0.5; memory_engine_mb = 1200; memory_app_mb = 100; memory_window_mb = 200; gpu_percent = $null; gpu_memory_mb = $null }
)
$summary = Get-Summary $meetings[0] $rows ([ordered]@{ app_version = '0.13.0'; on_battery = $false }) 'old'
Assert-Equal 3.4 $summary.cores_average 'average cores add the engine, app and window'
Assert-Equal 1500 $summary.memory_peak_mb 'peak memory adds them too'
Assert-Equal $null $summary.gpu_average_percent 'no graphics counters stays empty, not zero'
Assert-True $summary.complete 'a finished meeting is complete'
$empty = Get-Summary $meetings[0] @() ([ordered]@{}) 'old'
Assert-Equal $null $empty.cores_average 'no readings stays empty, not zero'
Assert-True ((Get-SummaryText $summary) -match 'parakeet-unified') 'the summary names the model'

Assert-True ((Get-SummaryText $empty) -match 'parakeet-unified') 'a summary without the PC details still prints'
$faster = Get-Summary $meetings[0] $rows ([ordered]@{ on_battery = $false }) 'new'
$faster.speed_times_real_time = 6.0; $faster.cores_average = 1.7
[IO.File]::WriteAllText((Join-Path $folder 'a.json'), (ConvertTo-Json $summary))
[IO.File]::WriteAllText((Join-Path $folder 'b.json'), (ConvertTo-Json $faster))
$text = (Get-ComparisonText (Get-Recordings $folder 'old') (Get-Recordings $folder 'new') 'old' 'new') -join "`n"
Assert-True ($text -match 'Speed \(times real time\)\s+3x\s+6x\s+\+100%') 'speed change'
Assert-True ($text -match 'cores used, average\s+3.4\s+1.7\s+-50%') 'processor change'
Assert-True ($text -notmatch 'like for like') 'matching recordings get no warning'
$faster.backend = 'CPU'
[IO.File]::WriteAllText((Join-Path $folder 'b.json'), (ConvertTo-Json $faster))
$text = (Get-ComparisonText (Get-Recordings $folder 'old') (Get-Recordings $folder 'new') 'old' 'new') -join "`n"
Assert-True ($text -match 'different backends') 'different backends are called out'
Assert-Equal 2.5 (Get-Middle @([pscustomobject]@{ v = 1 }, [pscustomobject]@{ v = 2 }, [pscustomobject]@{ v = 3 }, [pscustomobject]@{ v = 9 }) 'v') 'the middle of an even count'

# --- the whole script, against a stand-in for Shorthand ---
if ([Environment]::OSVersion.Platform -eq 'Win32NT') {
    $shell = (Get-Process -Id $PID).Path
    $source = @'
using System; using System.Diagnostics; using System.Reflection; using System.Threading;
class Program {
    static void Main(string[] args) {
        if (args.Length == 0) {
            var info = new ProcessStartInfo(Assembly.GetExecutingAssembly().Location, "--transcribe-worker");
            info.UseShellExecute = false;
            Process.Start(info);
            Thread.Sleep(90000);
        } else {
            var memory = new byte[200 * 1024 * 1024];
            for (int i = 0; i < memory.Length; i += 4096) memory[i] = 1;
            var clock = Stopwatch.StartNew();
            while (clock.Elapsed.TotalSeconds < 90) { }
            GC.KeepAlive(memory);
        }
    }
}
'@
    # Always built by Windows PowerShell: PowerShell 7 can't make an .exe.
    $code = Join-Path $folder 'stand-in.cs'
    $exe = Join-Path $folder 'shorthand-stand-in.exe'
    [IO.File]::WriteAllText($code, $source)
    & "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo "/out:$exe" $code
    $app = Start-Process -FilePath $exe -PassThru -WindowStyle Hidden
    $liveLog = Join-Path $folder 'live.log'
    $results = Join-Path $folder 'results'
    [IO.File]::WriteAllText($liveLog, "$($log[9])`n")
    try {
        $arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$script`" -Label live -IntervalSeconds 2 -MaxMinutes 1 " +
            "-ProcessName shorthand-stand-in -LogPath `"$liveLog`" -OutDir `"$results`""
        $output = Join-Path $folder 'output.txt'
        $recorder = Start-Process -FilePath $shell -ArgumentList $arguments -PassThru -NoNewWindow -RedirectStandardOutput $output
        [void]$recorder.Handle  # keeps the exit code readable
        Start-Sleep -Seconds 5
        foreach ($line in $log[0..6]) { [IO.File]::AppendAllText($liveLog, "$line`n"); Start-Sleep -Seconds 1 }
        [IO.File]::Delete($liveLog)
        foreach ($line in $log[7..9]) { [IO.File]::AppendAllText($liveLog, "$line`n") }
        if (-not $recorder.WaitForExit(40000)) { $recorder.Kill(); throw 'The recorder did not stop by itself.' }
        $printed = [IO.File]::ReadAllText($output)
        Write-Host $printed
        Assert-Equal 0 $recorder.ExitCode 'the recorder exits cleanly'
        $saved = (Get-Recordings $results 'live')[0]
        Assert-True $saved.complete 'the recorder stops when the meeting is done'
        Assert-Equal 3 $saved.speed_times_real_time 'it reads the live log, across a restart'
        Assert-True ($saved.cores_engine_average -gt 0.3 -and $saved.cores_engine_average -lt 1.5) "a busy worker is about one core ($($saved.cores_engine_average))"
        Assert-True ($saved.cores_busiest -lt 1.4) "no reading runs past the one core it uses ($($saved.cores_busiest))"
        Assert-True ($saved.memory_peak_mb -gt 200 -and $saved.memory_peak_mb -lt 600) "its memory is counted ($($saved.memory_peak_mb) MB)"
        Assert-Equal 12 $saved.app_file.Length 'the build is identified'
        Write-Host ([IO.File]::ReadAllText(@(Get-ChildItem $results -Filter *.csv)[0].FullName))
        $kept = $printed + (@(Get-ChildItem $results | ForEach-Object { [IO.File]::ReadAllText($_.FullName) }) -join '')
        Assert-True ($kept -notmatch 'secret|Friday') 'no transcript text is printed or saved'

        $compared = & $shell -NoProfile -ExecutionPolicy Bypass -File $script -Compare 'live,live' -OutDir $results
        Assert-True (($compared -join "`n") -match 'Speed \(times real time\)\s+3x\s+3x') '-Compare runs from the command line'
        $past = & $shell -NoProfile -ExecutionPolicy Bypass -File $script -PastMeetings -LogPath $path.Replace('handy.log', 'live.log') -OutDir $results
        Assert-True ($null -ne $past) '-PastMeetings runs from the command line'
        Assert-True (($past -join '') -notmatch 'secret') '-PastMeetings prints no transcript text'
    }
    finally {
        Get-CimInstance Win32_Process -Filter "Name = 'shorthand-stand-in.exe'" | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
        [void]$app
    }
}

Remove-Item -LiteralPath $folder -Recurse -Force -ErrorAction SilentlyContinue
if ($failures -gt 0) { Write-Host "$failures failed"; exit 1 }
Write-Host 'All passed.'
exit 0
