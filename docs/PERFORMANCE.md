# Recording performance on a real PC

`scripts/perf/record-performance.ps1` records how Shorthand performs during a
real meeting on Windows, and compares two recordings. It works with any build,
because it only reads what is already there: the timing lines Shorthand writes
to its log, and Windows' own process and graphics counters.

It keeps numbers only. No audio, transcript text or computer name is read into
a recording, and nothing leaves the PC. Recordings go to
`%LOCALAPPDATA%\ShorthandPerformance`, which OneDrive does not sync.

## Record a meeting

In PowerShell, from the repository folder, before the meeting:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\perf\record-performance.ps1 -Label new
```

Then hold the meeting as usual. The recorder waits for Shorthand to start
transcribing, stops by itself when the transcript is done, and prints a
summary. Ctrl+C ends it early and still saves what it has.

`-PastMeetings` instead shows the meetings Shorthand's log still holds, without
processor or memory figures. The log restarts at 500 KB, so it may only reach
back a few meetings.

## Compare two builds

Real meetings differ, so use the same audio for both: start a Meeting, play the
same five minutes of a video or podcast, and stop. Record once with each build,
under two labels, then:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\perf\record-performance.ps1 -Compare old,new
```

Record each build two or three times under the same label if you can. The
comparison uses the middle value. Plug a laptop in and stop other heavy work
first. The recorder notes how busy other programs were and says when that, or a
different model or backend, makes a comparison unfair.

### Old and new live transcription, without reinstalling

A build that uses the faster transcribe.cpp fork can switch its caching off.
With Shorthand open, note where it is installed:

```powershell
$app = @(Get-Process shorthand)[0].Path
```

Quit it from the tray, then start it from the same window with the switch set:

```powershell
$env:TRANSCRIBE_PARAKEET_NO_STREAM_CACHE = "1"
& $app
```

Record that as `old`. Quit it, start Shorthand the usual way, and record `new`.
Other builds ignore the switch, and it only affects Parakeet Unified English
and Nemotron Labs Unified ASR.

## What the numbers mean

- **Live text behind:** seconds of speech waiting for the model. A steady
  second or less means it is keeping up. A number that keeps growing means it
  can't.
  The model's own built-in delay, about 2 seconds for Parakeet Unified, comes
  on top and is the same for every build.
- **Speed:** seconds of speech handled per second of model work. With both
  sides of a meeting running, each side needs more than 1x.
- **Wait after stopping:** from pressing stop to the finished transcript.
- **Processor cores used:** Shorthand, its transcription workers and its
  windows. 1.0 is one core fully busy. The agent that writes the notes is left
  out, and is in the CSV as `helper`.
- **Memory:** private memory of the same processes.
- **Graphics card:** the busiest engine, as Task Manager shows it. Empty when
  Windows has no such counters.

Each recording is a `.json` summary and a `.csv` with one row every five
seconds, which opens in Excel.
