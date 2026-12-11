# Tests for scripts\play-rig.ps1 and scripts\watch-rig.ps1, run as a user would run them (separate processes),
# in a folder of their own: LVINUX_HOME points there, so nothing of a real setup is read or changed. A stand-in
# lvinux.exe (compiled here) plays the game's part; no game files are used.
#
#   Invoke-Pester .\scripts\tests            (Pester 3.4, as Windows 10 ships it, or later 3.x/4.x)
#
# ASCII only.
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$scripts = Split-Path -Parent $here
$launcher = Join-Path $scripts 'play-rig.ps1'
$watcher = Join-Path $scripts 'watch-rig.ps1'
$crashHelper = Join-Path $scripts 'crash-record.ps1'
$rigRules = Join-Path $scripts 'rig-rules.ps1'
. $rigRules
. $crashHelper

$root = Join-Path ([IO.Path]::GetTempPath()) ('play-rig-tests-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
$home_ = Join-Path $root 'home'
$game = Join-Path $root 'game\game_scarlett_master.exe'
$fake = Join-Path $root 'bin\lvinux.exe'
New-Item -ItemType Directory -Force (Join-Path $home_ 'logs'), (Join-Path $home_ 'cache\pipelines'), (Join-Path $home_ 'data\7952987A'), (Split-Path $game), (Split-Path $fake) | Out-Null
Set-Content $game 'placeholder' -Encoding ASCII
# The crash record's data directory and the preload's cache: this test's own, so a developer's
# lvinux.toml (data_dir, cache_dir) is never read.
$env:LVINUX_DATA_DIR = Join-Path $home_ 'data'
$env:LVINUX_CACHE_DIR = Join-Path $home_ 'cache'

# The stand-in: `play ... [--preload]` runs a `preload` child (exit code FAKE_PRELOAD_EXIT, 3 warm-done lines),
# then writes a 90-window play log and stays FAKE_PLAY_SECONDS; `warm ...` just stays FAKE_PLAY_SECONDS.
Add-Type -OutputType ConsoleApplication -OutputAssembly $fake -TypeDefinition @'
using System;
using System.Diagnostics;
using System.IO;
using System.Threading;
public static class Program {
    static int Seconds() { return int.Parse(Environment.GetEnvironmentVariable("FAKE_PLAY_SECONDS") ?? "2"); }
    public static int Main(string[] args) {
        string home = Environment.GetEnvironmentVariable("LVINUX_HOME");
        if (args.Length > 0 && args[0] == "warm") { Thread.Sleep(Seconds() * 1000); return 0; }
        if (args.Length > 0 && args[0] == "preload") {
            using (StreamWriter w = File.AppendText(Path.Combine(home, "cache", "pipelines", "warm-done.txt")))
                for (int i = 0; i < 3; i++) w.WriteLine("fp k" + Guid.NewGuid().ToString("N"));
            // Long enough for the launcher's watcher, which needs a few seconds to start, to see it.
            Thread.Sleep(8000);
            return int.Parse(Environment.GetEnvironmentVariable("FAKE_PRELOAD_EXIT") ?? "0");
        }
        Console.WriteLine("args: " + string.Join(" | ", args));
        if (Array.IndexOf(args, "--preload") >= 0) {
            Process child = Process.Start(new ProcessStartInfo(Process.GetCurrentProcess().MainModule.FileName, "preload C:\\game") { UseShellExecute = false });
            child.WaitForExit();
        }
        int pid = Process.GetCurrentProcess().Id;
        string log = Path.Combine(home, "logs", "lvinux-nvidia-play-20261128-000000-" + pid + ".log");
        using (StreamWriter w = new StreamWriter(log)) {
            w.WriteLine("# console=series-x build=release switches: LVINUX_MENU_CONSOLE=series-x LVINUX_MENU_RES=1440 LVINUX_MENU_DLSS=quality LVINUX_MENU_FRAMEGEN=2");
            DateTime t = new DateTime(2026, 11, 28, 12, 0, 0, DateTimeKind.Utc);
            for (int i = 0; i < 90; i++)
                w.WriteLine(t.AddSeconds(i).ToString("yyyy-MM-ddTHH:mm:ss.ffffffZ") + "  INFO lvinux_gpu::frame_times: frame times: 30 frames, median 33.3 ms, p95 40.0, p99 45.0, longest 50.0");
            w.WriteLine(t.AddSeconds(91).ToString("yyyy-MM-ddTHH:mm:ss.ffffffZ") + "  INFO lvinux_hle::modules::lifecycle: title suspended; ending the title");
        }
        Thread.Sleep(Seconds() * 1000);
        return 0;
    }
}
'@

function Invoke-Launcher([string[]]$more) {
    $env:LVINUX_HOME = $home_
    $all = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $launcher, '-Exe', $game, '-LVInux', $fake, '-NoFullscreen', '-Yes') + $more
    $out = & powershell @all 2>&1 | ForEach-Object { "$_" }
    return ($out -join "`n")
}

function New-Log([string]$name, [double[]]$ms, [string[]]$extra) {
    $t = [datetime]'2026-11-28T12:00:00'
    $lines = @('# console=series-x build=release switches: LVINUX_MENU_CONSOLE=series-x LVINUX_MENU_RES=1440 LVINUX_MENU_DLSS=quality LVINUX_MENU_FRAMEGEN=0')
    for ($i = 0; $i -lt $ms.Count; $i++) {
        $lines += ('{0:yyyy-MM-ddTHH:mm:ss}.000000Z  INFO lvinux_gpu::frame_times: frame times: 30 frames, median {1} ms, p95 40.0, p99 45.0, longest 50.0' -f $t.AddSeconds($i), $ms[$i].ToString([Globalization.CultureInfo]::InvariantCulture))
    }
    $lines += $extra
    $path = Join-Path $home_ "logs\$name"
    Set-Content $path $lines -Encoding ASCII
    return $path
}

function New-Data([string]$name) {
    $dir = Join-Path $root $name
    New-Item -ItemType Directory -Force (Join-Path $dir '7952987A') | Out-Null
    return $dir
}

function New-Runs([object[]]$rows) {
    $file = Join-Path $home_ 'rig-runs.csv'
    $rows | ForEach-Object { [pscustomobject]$_ } | Export-Csv $file -NoTypeInformation -Encoding UTF8
}

function Row([string]$variant, [double]$fps, [int]$seconds = 300) {
    [ordered]@{ When = '2026-11-28 12:00'; Log = 'x.log'; Console = 'series-x'; Res = '1440'; Dlss = 'quality'; FrameGen = '2'; Cores = 'layer'
        Workers = ''; Room = ''; GameSeconds = $seconds; FpsMedian = $fps; FpsLow = $fps - 3; Stalls = 2; MinCommitMB = ''; OutOfMemory = 0; Ended = 'closed'
        Variant = $variant; CommitStartGB = 33; MinCommitFreeGB = 12; PeakGameGB = 20 }
}

try {
    Describe 'the scripts' {
        It 'parse, and are ASCII only (Windows PowerShell 5.1 reads them as ANSI)' {
            # Every launcher and test under scripts\, and any at the repository root: a list
            # here missed two files once, so the check enumerates instead of naming them.
            $files = @(Get-ChildItem -Path $scripts -Filter '*.ps1' -File -Recurse) +
                @(Get-ChildItem -Path (Split-Path -Parent $scripts) -Filter '*.ps1' -File)
            ($files.Count -ge 10) | Should Be $true
            foreach ($f in $files) {
                $errors = $null
                [void][Management.Automation.Language.Parser]::ParseFile($f.FullName, [ref]$null, [ref]$errors)
                $errors.Count | Should Be 0
                ([regex]::Matches([IO.File]::ReadAllText($f.FullName), '[^\x00-\x7F]')).Count | Should Be 0
            }
        }
    }

    Describe 'the frame-generation memory rule' {
        It 'admits a nominal 12 GB card, refuses 8 GB, and keeps unknown memory permissive' {
            # nvidia-smi reports below nominal: a 16 GB card 16376 MB, a 12 GB card about 12282.
            (Test-FrameGenVram 12282) | Should Be $true
            (Test-FrameGenVram 8192) | Should Be $false
            (Test-FrameGenVram 0) | Should Be $true
        }
    }

    Describe 'the RTX generation rule' {
        It 'reads GeForce and workstation cards as the layer does' {
            # The names the layer's rtx_generation is pinned on (lvinux-gpu, streamline.rs).
            (Get-RtxGeneration 'NVIDIA GeForce RTX 4070 SUPER') | Should Be 40
            (Get-RtxGeneration 'RTX 5070 Ti') | Should Be 50
            (Get-RtxGeneration 'Quadro RTX 6000') | Should Be 20
            (Get-RtxGeneration 'Quadro RTX 8000') | Should Be 20
            (Get-RtxGeneration 'RTX A4000') | Should Be 30
            (Get-RtxGeneration 'RTX A5000') | Should Be 30
            (Get-RtxGeneration 'RTX PRO 6000 Blackwell') | Should Be 50
            (Get-RtxGeneration 'GeForce RTX 4090 D') | Should Be 40
            (Get-RtxGeneration 'RTX 4060 Laptop GPU') | Should Be 40
            (Get-RtxGeneration 'RTX 2080 Ti') | Should Be 20
            # Not an RTX card, and a mark the notice's font may leave out (#1028).
            (Get-RtxGeneration 'NVIDIA GeForce GTX 1080') | Should Be 0
            (Get-RtxGeneration 'NVIDIA GeForce RTX(TM) 5080') | Should Be 50
        }
    }

    Describe 'the GPU-scheduling rule' {
        It 'treats an absent HwSchMode as on under Windows 11, as play-gta6-framegen does' {
            (Test-HagsOn $null 22621) | Should Be $true
            (Test-HagsOn $null 19045) | Should Be $false
            (Test-HagsOn 2 19045) | Should Be $true
            (Test-HagsOn 1 22621) | Should Be $false
            (Test-HagsOn 0 22621) | Should Be $false
        }
    }

    Describe 'the frame-generation GPU-scheduling notice' {
        It 'says nothing when frame generation was not asked for' {
            # Mode 2 of play-gta6-framegen.ps1 runs without it; the warning would be noise.
            (Get-FrameGenHagsNotice $false $false) | Should BeNullOrEmpty
            (Get-FrameGenHagsNotice $true $true) | Should BeNullOrEmpty
            (Get-FrameGenHagsNotice $true $false) | Should Match 'GPU scheduling is off'
        }
    }

    Describe 'the starting-game rule' {
        It 'keeps a young or preloading windowless game out of the leftover list' {
            # A game with a window is never left behind; a young one, or one whose preload child
            # still runs, is starting; an older windowless one is the F1 SAVE AND RESTART leftover.
            (Test-GameLeftBehind $true 9999 $false) | Should Be $false
            (Test-GameLeftBehind $false 10 $false) | Should Be $false
            (Test-GameLeftBehind $false 10 $true) | Should Be $false
            (Test-GameLeftBehind $false ($GameStartGraceSeconds + 60) $false) | Should Be $true
        }

        It 'wires the live-preload flag into the rule at the call site' {
            # The rule above is called directly, so a call site that dropped its third argument
            # would still pass this suite: an old windowless game whose preload child still runs
            # would then be offered to be ended. Pin the wiring.
            $text = [IO.File]::ReadAllText($launcher)
            ($text -match 'Test-GameLeftBehind\s+\$i\.Window\s+\$i\.Age\s+\(\$preloading\.ContainsKey\(\$i\.Id\)\)') | Should Be $true
        }
    }

    Describe '-Summary' {
        It 'calls a run with out-of-memory errors and a crash record a crash' {
            $log = New-Log 'lvinux-nvidia-play-20261128-120000-4196.log' @(33.3, 33.3, 400, 33.3) @('2026-11-28T12:00:05.0Z  WARN lvinux_gpu::host: no shared buffer error=Not enough memory (0x8007000E) size=4194304')
            Set-Content (Join-Path $home_ 'data\7952987A\crashes.log') @('unix time 1795867205, process 4196', 'LVInux: host GPU failure: out of memory') -Encoding ASCII
            $out = Invoke-Launcher @('-Summary', '-Log', $log)
            $out | Should Match 'it crashed'
            $out | Should Match 'host GPU failure'
            $out | Should Match '1 out-of-memory errors'
            $out | Should Match '1 s under 10 fps'
        }
        It 'finds a foxhound-named log its crash record without a pid in the name: the newest in the run' {
            # play-foxhound.ps1 (and the Steam program) name their logs with no process id, so the record
            # cannot be joined by pid: the newest record inside the run's own window is that run's.
            $log = New-Log 'lvinux-nvidia-20261128-120500.log' @(33.3, 33.3) @()
            # Its own data dir: records another It left in <home>\data are not this run's.
            $data = New-Data 'fox-data'
            Set-Content (Join-Path $data '7952987A\crashes.log') @('unix time 1795867202, process 4196', 'LVInux: host GPU failure: out of memory (in window)') -Encoding ASCII
            New-Item -ItemType Directory -Force (Join-Path $data 'F00DF00D') | Out-Null
            Set-Content (Join-Path $data 'F00DF00D\crashes.log') @('unix time 1795867204, process 777', 'LVInux: host GPU failure: device removed') -Encoding ASCII
            New-Item -ItemType Directory -Force (Join-Path $data '0LD0') | Out-Null
            Set-Content (Join-Path $data '0LD0\crashes.log') @('unix time 1795850000, process 4196', 'LVInux: host GPU failure: stale record') -Encoding ASCII
            $saved = $env:LVINUX_DATA_DIR
            try {
                $env:LVINUX_DATA_DIR = $data
                $out = Invoke-Launcher @('-Summary', '-Log', $log)
            } finally { $env:LVINUX_DATA_DIR = $saved }
            $out | Should Match 'it crashed'
            $out | Should Match 'host GPU failure: device removed'
            $out | Should Not Match 'out of memory'
            $out | Should Not Match 'stale record'
        }
        It 'honours LVINUX_DATA_DIR for the crash record' {
            $moved = Join-Path $root 'moved-data'
            New-Item -ItemType Directory -Force (Join-Path $moved '7952987A') | Out-Null
            $log = New-Log 'lvinux-nvidia-play-20261128-120000-555.log' @(33.3, 33.3) @()
            Set-Content (Join-Path $home_ 'data\7952987A\crashes.log') @('unix time 1795867200, process 555', 'wrong data dir record') -Encoding ASCII
            Set-Content (Join-Path $moved '7952987A\crashes.log') @('unix time 1795867203, process 555', 'LVInux: host GPU failure: device hung (relocated)') -Encoding ASCII
            $saved = $env:LVINUX_DATA_DIR
            try {
                $env:LVINUX_DATA_DIR = $moved
                $out = Invoke-Launcher @('-Summary', '-Log', $log)
            } finally { $env:LVINUX_DATA_DIR = $saved }
            $out | Should Match 'it crashed'
            $out | Should Match 'device hung \(relocated\)'
            $out | Should Not Match 'wrong data dir record'
        }
        It 'leaves menus out and calls a run with its closing line closed' {
            $log = New-Log 'lvinux-nvidia-play-20261128-120000-77.log' @(2.0, 2.0, 33.3, 33.3, 33.3) @('2026-11-28T12:00:09.0Z  INFO lvinux_hle::modules::lifecycle: title suspended; ending the title')
            $data = New-Data 'close-data'
            Set-Content (Join-Path $data '7952987A\crashes.log') @('unix time 1795850000, process 555', 'LVInux: host GPU failure: stale record') -Encoding ASCII
            $saved = $env:LVINUX_DATA_DIR
            try {
                $env:LVINUX_DATA_DIR = $data
                $out = Invoke-Launcher @('-Summary', '-Log', $log)
            } finally { $env:LVINUX_DATA_DIR = $saved }
            $out | Should Match 'it was closed'
            $out | Should Match 'of it 3 s in the game'
            $out | Should Match 'median 30\.0 fps'
        }
        It 'does not take a stale record for a run that closed normally' {
            # The record file is append-only: a crash from an earlier run must not be joined to a
            # log whose last line says the title was closed.
            $log = New-Log 'lvinux-nvidia-20261128-121000.log' @(33.3, 33.3) @('2026-11-28T12:00:09.0Z  INFO lvinux_hle::modules::lifecycle: title suspended; ending the title')
            $data = New-Data 'stale-data'
            Set-Content (Join-Path $data '7952987A\crashes.log') @('unix time 1795850000, process 4196', 'LVInux: host GPU failure: out of memory (from an earlier run)') -Encoding ASCII
            $saved = $env:LVINUX_DATA_DIR
            try {
                $env:LVINUX_DATA_DIR = $data
                $out = Invoke-Launcher @('-Summary', '-Log', $log)
            } finally { $env:LVINUX_DATA_DIR = $saved }
            $out | Should Match 'it was closed'
            $out | Should Not Match 'it crashed'
        }
        It 'takes a record at the hang limit and not one after it' {
            # A crash record is written when the process dies, after the log's last line; the
            # helper allows a 900 s hang. This log ends at 12:00:01 = 1795867201, so +900 is
            # 1795868101 and must count, while +901 must not (a later run that reused the pid
            # would land there).
            $log = New-Log 'lvinux-nvidia-20261128-122000.log' @(33.3, 33.3) @()
            $data = New-Data 'ceiling-data'
            Set-Content (Join-Path $data '7952987A\crashes.log') @('unix time 1795868101, process 4196', 'LVInux: host GPU failure: at the hang limit') -Encoding ASCII
            New-Item -ItemType Directory -Force (Join-Path $data 'F00DF00D') | Out-Null
            Set-Content (Join-Path $data 'F00DF00D\crashes.log') @('unix time 1795868102, process 777', 'LVInux: host GPU failure: after the run') -Encoding ASCII
            $saved = $env:LVINUX_DATA_DIR
            try {
                $env:LVINUX_DATA_DIR = $data
                $out = Invoke-Launcher @('-Summary', '-Log', $log)
            } finally { $env:LVINUX_DATA_DIR = $saved }
            $out | Should Match 'it crashed'
            $out | Should Match 'at the hang limit'
            $out | Should Not Match 'after the run'
        }
    }

    Describe 'the crash-record helper' {
        It 'returns no record for an empty log path instead of throwing' {
            # watch-rig.ps1 passes $s.Log, which is '' until a lvinux-nvidia-*.log appears.
            (Get-LvinuxCrashRecord -LogPath '') | Should BeNullOrEmpty
        }
    }

    Describe 'the runtime config file' {
        It 'reads cache and data paths from LVINUX_CONFIG as the runtime does' {
            $cfg = Join-Path $root 'lvinux.toml'
            $cache = Join-Path $root 'cfg-cache'
            $data = Join-Path $root 'cfg-data'
            Set-Content $cfg @('[paths]', "cache_dir = '$cache'", "data_dir = '$data'") -Encoding ASCII
            $savedConfig = $env:LVINUX_CONFIG; $savedCache = $env:LVINUX_CACHE_DIR; $savedData = $env:LVINUX_DATA_DIR
            try {
                $env:LVINUX_CONFIG = $cfg
                $env:LVINUX_CACHE_DIR = $null
                $env:LVINUX_DATA_DIR = $null
                (Get-LvinuxCacheDir $home_) | Should Be $cache
                (Get-LvinuxDataDir $home_) | Should Be $data
                (Get-LvinuxTomlValue 'cache_dir') | Should Be $cache
            } finally {
                $env:LVINUX_CONFIG = $savedConfig; $env:LVINUX_CACHE_DIR = $savedCache; $env:LVINUX_DATA_DIR = $savedData
            }
        }
        It 'counts a preload in lvinux.toml''s cache_dir, not only LVINUX_HOME\cache' {
            # play-rig used to read only LVINUX_CACHE_DIR or $vhome\cache: a [paths] cache_dir
            # in the file the runtime reads was invisible.
            $cfgCache = Join-Path $root 'toml-cache'
            New-Item -ItemType Directory -Force (Join-Path $cfgCache 'pipelines') | Out-Null
            Set-Content (Join-Path $cfgCache 'pipelines\warm-done.txt') @('fp a', 'fp b') -Encoding ASCII
            $cfg = Join-Path $root 'lvinux-cache.toml'
            Set-Content $cfg @('[paths]', "cache_dir = '$cfgCache'") -Encoding ASCII
            $savedConfig = $env:LVINUX_CONFIG; $savedCache = $env:LVINUX_CACHE_DIR
            try {
                $env:LVINUX_CONFIG = $cfg
                $env:LVINUX_CACHE_DIR = $null
                (Invoke-Launcher @('-Check')) | Should Match 'partly done \(2 pipelines built so far\)'
            } finally {
                $env:LVINUX_CONFIG = $savedConfig; $env:LVINUX_CACHE_DIR = $savedCache
            }
        }
    }

    Describe '-Compare' {
        It 'gives a verdict with three long runs a side, and ignores untagged and short runs' {
            New-Runs @((Row 'cores=layer' 30), (Row 'cores=layer' 29.8), (Row 'cores=layer' 30.2), (Row 'cores=pcores' 33), (Row 'cores=pcores' 32.8), (Row 'cores=pcores' 33.1), (Row 'cores=pcores' 5 20), (Row '' 10))
            $out = Invoke-Launcher @('-Compare')
            $out | Should Match 'cores=pcores vs cores=layer: \+10\.0 % median fps'
            $out | Should Not Match 'not enough runs'
            $out | Should Match 'took up to 21\.0 GB of commit'
        }
        It 'calls a difference under 3 % noise' {
            New-Runs @((Row 'room=80' 30), (Row 'room=80' 30), (Row 'room=80' 30), (Row 'room=84' 30.5), (Row 'room=84' 30.5), (Row 'room=84' 30.5))
            (Invoke-Launcher @('-Compare')) | Should Match 'no clear winner'
        }
        It 'asks for more runs below three a side' {
            New-Runs @((Row 'cores=layer' 30), (Row 'cores=pcores' 33))
            (Invoke-Launcher @('-Compare')) | Should Match 'not enough runs yet'
        }
    }

    Describe '-Check' {
        It 'passes -Set values with commas whole, and splits only before another LVINUX_ name' {
            $out = Invoke-Launcher @('-Check', '-Set', 'LVINUX_LEAVE_OUT=aa,bb,LVINUX_AMBIENT=0')
            $out | Should Match '--set LVINUX_LEAVE_OUT=aa,bb --set LVINUX_AMBIENT=0'
        }
        It 'starts nothing' {
            $before = @(Get-ChildItem (Join-Path $home_ 'logs') -Filter 'lvinux-nvidia-play-*.log').Count
            [void](Invoke-Launcher @('-Check'))
            @(Get-ChildItem (Join-Path $home_ 'logs') -Filter 'lvinux-nvidia-play-*.log').Count | Should Be $before
        }
    }

    Describe 'leftover lvinux.exe processes' {
        It 'calls a warm worker whose parent is gone left behind, and one whose parent runs work in progress' {
            $env:LVINUX_HOME = $home_; $env:FAKE_PLAY_SECONDS = '40'
            # An orphan: started by a PowerShell that ends at once.
            # (WaitForExit on the PowerShell alone: Start-Process -Wait in 5.1 also waits for what it started.)
            $starter = Start-Process powershell -WindowStyle Hidden -PassThru -ArgumentList @('-NoProfile', '-Command', "Start-Process '$fake' -ArgumentList 'warm','--these','1' -WindowStyle Hidden")
            $starter.WaitForExit()
            # Not an orphan: started by this test, which is still running.
            $mine = Start-Process $fake -ArgumentList 'warm', '--these', '2' -WindowStyle Hidden -PassThru
            Start-Sleep -Seconds 2
            try {
                $orphan = Get-CimInstance Win32_Process -Filter "Name='lvinux.exe'" | Where-Object { $_.CommandLine -match '--these 1' } | Select-Object -First 1
                $orphan | Should Not BeNullOrEmpty
                $out = Invoke-Launcher @('-Check')
                $out | Should Match ("pid {0}, warm, [\d.]+ GB committed, its parent is gone \(left behind\)" -f $orphan.ProcessId)
                $out | Should Match ("pid {0}, warm, [\d.]+ GB committed, its parent is still running" -f $mine.Id)
                # -Yes takes the default answer, no: nothing is ended.
                (Get-Process -Id $orphan.ProcessId -ErrorAction SilentlyContinue) | Should Not BeNullOrEmpty
            } finally {
                Get-CimInstance Win32_Process -Filter "Name='lvinux.exe'" | Where-Object { $_.ExecutablePath -eq $fake } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
                $env:FAKE_PLAY_SECONDS = $null
            }
        }
    }

    Describe 'the shader preload' {
        It 'counts a preload that exits with 1 as stopped early, and one that exits with 0 as done' {
            $env:FAKE_PLAY_SECONDS = '8'
            $env:FAKE_PRELOAD_EXIT = '1'
            $out = Invoke-Launcher @('-Preload', 'yes')
            $out | Should Match 'shader preload stopped early \(ended with code 1\): 3 pipelines built so far'
            (Invoke-Launcher @('-Check')) | Should Match 'partly done \(3 pipelines built so far\)'
            $env:FAKE_PRELOAD_EXIT = '0'
            $out = Invoke-Launcher @('-Preload', 'auto')
            $out | Should Match 'shader preload complete \(6 pipelines built in all\)'
            (Invoke-Launcher @('-Check')) | Should Match 'shaders already preloaded'
            $env:FAKE_PRELOAD_EXIT = $null
        }
        It 'does not ask again after skip for this version' {
            $state = Join-Path $home_ 'rig-launcher.json'
            $s = Get-Content $state -Raw | ConvertFrom-Json
            $key = $s.preloaded
            $s.PSObject.Properties.Remove('preloaded')
            $s | Add-Member -NotePropertyName preloadSkip -NotePropertyValue $key -Force
            $s | ConvertTo-Json | Set-Content $state
            $out = Invoke-Launcher @('-Check')
            $out | Should Match 'shader preload skipped for this lvinux.exe and driver'
            $out | Should Not Match '--preload'
        }
        It 'records the run with its memory columns, keeping older rows' {
            New-Runs @((Row '' 29))
            $env:FAKE_PLAY_SECONDS = '12'
            $out = Invoke-Launcher @('-Preload', 'no', '-Try', 'cores')
            $rows = @(Import-Csv (Join-Path $home_ 'rig-runs.csv'))
            $rows.Count | Should Be 2
            # -Try cores has a variant only on a hybrid CPU (fast and slow cores); on a CPU with
            # one kind of core the launcher warns and the row keeps an empty Variant. Detect which
            # from the rig line it prints, so this holds on any host, CI runners included.
            if ($out -match 'fast cores .* slow cores') {
                $rows[1].Variant | Should Match '^cores=(layer|pcores)$'
            } else {
                $out | Should Match 'this CPU has one kind of core'
                $rows[1].Variant | Should BeNullOrEmpty
            }
            $rows[1].GameSeconds | Should Be '90'
            $rows[1].CommitStartGB | Should Not BeNullOrEmpty
            $rows[1].PeakGameGB | Should Not BeNullOrEmpty
            $env:FAKE_PLAY_SECONDS = $null
        }
    }

    Describe 'a game that is still starting' {
        It 'is called starting, not left behind, while it has no window yet' {
            # A second launcher must not offer to end a start that has not opened its window: the
            # old rule called every windowless game left behind.
            $env:LVINUX_HOME = $home_; $env:FAKE_PLAY_SECONDS = '30'
            $p = Start-Process $fake -ArgumentList 'play', 'x' -WindowStyle Hidden -PassThru
            Start-Sleep -Seconds 2
            try {
                $out = Invoke-Launcher @('-Check')
                $out | Should Match ("pid {0}, game, [\d.]+ GB committed, no window yet \(still starting\)" -f $p.Id)
                $out | Should Not Match ("pid {0}, game, .*\(left behind\)" -f $p.Id)
            } finally {
                Get-CimInstance Win32_Process -Filter "Name='lvinux.exe'" | Where-Object { $_.ExecutablePath -eq $fake } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
                $env:FAKE_PLAY_SECONDS = $null
            }
        }
    }

    Describe 'watch-rig.ps1' {
        It 'reports the end of a run from its log, bounded' {
            Remove-Item (Join-Path $home_ 'logs\*') -Force
            # The fake run's pid is arbitrary; no record left by another It may carry it.
            Set-Content (Join-Path $home_ 'data\7952987A\crashes.log') @('unix time 1795850000, process 555', 'LVInux: host GPU failure: stale record') -Encoding ASCII
            $env:LVINUX_HOME = $home_; $env:FAKE_PLAY_SECONDS = '6'
            $play = Start-Process $fake -ArgumentList 'play', 'x' -WindowStyle Hidden -PassThru
            $out = & powershell -NoProfile -ExecutionPolicy Bypass -File $watcher -ReportEvery 3 -MaxMinutes 2 2>&1 | ForEach-Object { "$_" }
            $text = $out -join "`n"
            $text | Should Match 'lvinux.exe started'
            $text | Should Match 'GAME ENDED, closed normally'
            $text | Should Match '90 s in game, rendered fps median 30\.0'
            $env:FAKE_PLAY_SECONDS = $null
        }
    }
} finally {
    Get-CimInstance Win32_Process -Filter "Name='lvinux.exe'" | Where-Object { $_.ExecutablePath -eq $fake } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    $env:LVINUX_HOME = $null
    $env:LVINUX_DATA_DIR = $null
    $env:LVINUX_CACHE_DIR = $null
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}
