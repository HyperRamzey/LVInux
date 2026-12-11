# Where a run's crash record is, shared by play-rig.ps1 and watch-rig.ps1.
#
# `lvinux play` names its log `lvinux-nvidia-play-<date>-<pid>.log`, and its crash record is the
# one whose `process` line carries that pid. play-foxhound.ps1 (and the Steam program) name theirs
# `lvinux-nvidia-<date>-<time>.log`, with no pid in the name: theirs is the newest record.
#
# The record file is append-only, so "newest" -- or a pid, which Windows reuses -- can name a
# crash from an earlier run. A record is this run's only if its time falls inside the run's
# window: the log's own first and last timestamps (or, with none, the log file's write time).
#
# The data and cache directories are the runtime's (crates/lvinux-core/src/config.rs):
# LVINUX_DATA_DIR / LVINUX_CACHE_DIR, else lvinux.toml's `data_dir` / `cache_dir` (LVINUX_CONFIG
# names the file, else ./lvinux.toml), else <LVINUX_HOME or %LOCALAPPDATA%\lvinux>\data or
# \cache. The launchers run the title from the repository (play.ps1, play-foxhound.ps1 and
# play-rig.ps1 Push-Location), so the runtime's ./lvinux.toml is the repository one read here.
# A relative LVINUX_CONFIG is resolved against it too: the runtime's working directory is the
# repository, so a relative name means the repository's file, not the caller's.
# ASCII only.

# The repository root, from this file's folder (scripts\). Captured at dot-source time: a later
# call can come from scripts\tests (which dot-sources this file), where $PSScriptRoot is its own.
$LvinuxRepo = Split-Path -Parent $PSScriptRoot

# A quoted value from the runtime's config file. A relative path is resolved against the
# repository, the working directory the launchers give the runtime.
function Get-LvinuxTomlValue([string]$Key) {
    $config = if ($env:LVINUX_CONFIG) { $env:LVINUX_CONFIG } else { Join-Path $LvinuxRepo 'lvinux.toml' }
    if (-not [IO.Path]::IsPathRooted($config)) { $config = Join-Path $LvinuxRepo $config }
    if (-not (Test-Path -LiteralPath $config)) { return $null }
    $m = [regex]::Match([IO.File]::ReadAllText($config), "(?m)^\s*" + [regex]::Escape($Key) + "\s*=\s*['""]([^'""]+)['""]")
    if (-not $m.Success) { return $null }
    $v = $m.Groups[1].Value
    if (-not [IO.Path]::IsPathRooted($v)) { $v = Join-Path $LvinuxRepo $v }
    return $v
}

# Not -Home: $HOME is an automatic variable, and PowerShell refuses to bind a parameter over it.
function Get-LvinuxDataDir([string]$LvinuxHome) {
    if ($env:LVINUX_DATA_DIR) { return $env:LVINUX_DATA_DIR }
    $v = Get-LvinuxTomlValue 'data_dir'
    if ($v) { return $v }
    return (Join-Path $LvinuxHome 'data')
}

# The cache root, where a preload writes pipelines\warm-done.txt.
function Get-LvinuxCacheDir([string]$LvinuxHome) {
    if ($env:LVINUX_CACHE_DIR) { return $env:LVINUX_CACHE_DIR }
    $v = Get-LvinuxTomlValue 'cache_dir'
    if ($v) { return $v }
    return (Join-Path $LvinuxHome 'cache')
}

# The run's window, in unix seconds: the first and last timestamps in its log. A crash record is
# written when the process dies -- after the last line, possibly a hang later -- and the clocks
# are the same machine's, so the caller applies slack to both ends.
function Get-LvinuxRunWindow([string]$LogPath) {
    if (-not (Test-Path -LiteralPath $LogPath)) { return $null }
    $stamps = New-Object System.Collections.Generic.List[long]
    $lines = @(Get-Content -LiteralPath $LogPath -TotalCount 40 -ErrorAction SilentlyContinue) +
        @(Get-Content -LiteralPath $LogPath -Tail 40 -ErrorAction SilentlyContinue)
    foreach ($line in $lines) {
        $m = [regex]::Match($line, '^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})')
        if ($m.Success) {
            $t = [datetime]::ParseExact($m.Groups[1].Value, 'yyyy-MM-ddTHH:mm:ss', [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]::AssumeUniversal)
            $stamps.Add(([DateTimeOffset]$t).ToUnixTimeSeconds())
        }
    }
    if ($stamps.Count) {
        return [pscustomobject]@{
            Start = ($stamps | Measure-Object -Minimum).Minimum
            End = ($stamps | Measure-Object -Maximum).Maximum
        }
    }
    $written = ([DateTimeOffset](Get-Item -LiteralPath $LogPath).LastWriteTimeUtc).ToUnixTimeSeconds()
    return [pscustomobject]@{ Start = $written; End = $written }
}

function Get-LvinuxCrashRecord {
    # No path, no record: watch-rig.ps1 passes $s.Log, which is '' until a log appears.
    param([AllowEmptyString()][string]$LogPath, [string]$LvinuxHome)
    if (-not $LogPath) { return $null }
    if (-not $LvinuxHome) {
        $LvinuxHome = if ($env:LVINUX_HOME) { $env:LVINUX_HOME } else { Join-Path $env:LOCALAPPDATA 'lvinux' }
    }
    $window = Get-LvinuxRunWindow $LogPath
    if (-not $window) { return $null }
    # A record cannot predate the run's first line by more than a minute (a buffered first line),
    # nor follow its last by more than the hang that ended it.
    $floor = $window.Start - 60
    $ceiling = $window.End + 900
    $name = Split-Path -Path $LogPath -Leaf
    # Only a play-named log carries its process id; a foxhound-named one does not.
    $procId = $null
    if ($name -match '^lvinux-nvidia-play-.*-(\d+)\.log$') { $procId = $Matches[1] }
    $data = Get-LvinuxDataDir $LvinuxHome
    $files = @(Get-ChildItem -LiteralPath $data -Directory -ErrorAction SilentlyContinue |
        ForEach-Object { Join-Path $_.FullName 'crashes.log' } | Where-Object { Test-Path -LiteralPath $_ })
    if (-not $files.Count) { return $null }
    $match = $null
    $newest = $null
    $newestAt = [long]::MinValue
    foreach ($file in $files) {
        $text = @(Get-Content -LiteralPath $file -ErrorAction SilentlyContinue)
        for ($i = 0; $i -lt $text.Count - 1; $i++) {
            if ($text[$i] -match '^unix time (\d+), process (\d+)\s*$') {
                $at = [long]$Matches[1]
                $proc = $Matches[2]
                if ($at -lt $floor -or $at -gt $ceiling) { continue }
                if ($at -gt $newestAt) { $newestAt = $at; $newest = $text[$i + 1] }
                if ($procId -and $proc -eq $procId) { $match = $text[$i + 1] }
            }
        }
    }
    if ($match) { return $match }
    if (-not $procId) { return $newest }
    return $null
}
