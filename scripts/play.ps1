# Starts the title with the settings this fork is played with (README.md, "How to run it").
# It runs as the Series X, at 2560x1440, with DLSS Quality; -SeriesS runs the older Series S
# measurement profile at 1280x720.
#   scripts\play.ps1 -Exe <path of your own copy's executable>
# -SeriesS      Series S at 1280x720 (the older measurement profile; the default is Series X 1440p)
# -Safe         without the newer, faster ways (the first thing to try when something is wrong)
# -RayTracing   the title's own ray-traced indirect light: lit interiors, about a third slower
# -Build        target\diag (the default, the build all measurements are of) or target\release
# -More         other settings: -More @{LVINUX_PANEL='1'}
# Device-removed data keeps page faults only (LVINUX_D3D12_DRED=faults): the runtime's breadcrumbs
# after every command (=light) cost an RTX 2080 Ti about 37 ms of card time a frame. For a device
# loss: -More @{LVINUX_D3D12_DRED='light'}
# Run it from a normal window, not as administrator: the driver then keeps its shader cache elsewhere.
# These are the settings docs\findings.md was measured with, at 1280x720 (-SeriesS); the default start
# is the quality profile. scripts\play-foxhound.ps1 and lvinux.exe play set
# more since (the heaps' records at the submit, write-combined copies left on the card, the texture pool's): to
# compare with those, pass them with -More.
param(
    [Parameter(Mandatory)][string]$Exe,
    [switch]$SeriesS,
    [switch]$Safe,
    [switch]$RayTracing,
    [ValidateSet('diag', 'release')][string]$Build = 'diag',
    [hashtable]$More = @{}
)
$settings = @{
    LVINUX_TEXTURE_NO_WAIT = '1'; LVINUX_RELAY = '2'; LVINUX_WIDE_BACK = '1'; LVINUX_CARD_REHASH_RUNS = '1'
    LVINUX_JOIN_COPIES = '1'; LVINUX_INDIRECT_WINDOW = '1'; LVINUX_RELAY_COPY = '1'; LVINUX_CARD_STEPS = '2'
    LVINUX_INDIRECT_BATCH = '2'; LVINUX_MAP_THREADS = '1'; LVINUX_TITLE_PRIORITIES = '0'; LVINUX_CARD_AWAKE = '0'
    LVINUX_SHOW_AFTER = '1'; LVINUX_AMBIENT = '0.8'; LVINUX_D3D12_DRED = 'faults'; LVINUX_SKIP_PIPELINES = 'none'
    LVINUX_MENU_DLSS = 'quality'; LVINUX_DLSS = '1'; LVINUX_DLSS_MODE = 'quality'
}
$settings.LVINUX_DISPLAY_MODE = if ($SeriesS) { '1280x720' } else { '2560x1440' }
if ($Safe) {
    $settings.LVINUX_UNDER_WIDE = '0'; $settings.LVINUX_LAND_ECHO = '0'
} else {
    $settings.LVINUX_THIN = '1'; $settings.LVINUX_JOIN_PARTS = '8'; $settings.LVINUX_UPLOAD_AHEAD = '1'
}
if ($RayTracing) { $settings.LVINUX_BVH_BUILDER = '1' }
foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }

$lvinux = Join-Path $PSScriptRoot "..\target\$Build\lvinux.exe"
if (-not (Test-Path $lvinux)) { Write-Host "No $lvinux. Build it first (README.md)."; exit 1 }
if (-not (Test-Path $Exe)) { Write-Host "No $Exe."; exit 1 }
# (Other settings left over in this window go; where your files are, and which card, stay: the launcher's KEPT,
# apps\lvinux\src\play.rs. Without LVINUX_HOME here the files went to %LOCALAPPDATA%, #751.)
$paths = 'LVINUX_MENU_PAD', 'LVINUX_HOME', 'LVINUX_ADAPTER', 'LVINUX_CONFIG', 'LVINUX_GAME_DIR', 'LVINUX_CACHE_DIR', 'LVINUX_DATA_DIR', 'LVINUX_STREAMLINE_DIR', 'LVINUX_FIDELITYFX_DIR', 'LVINUX_LOG'
Get-ChildItem Env:LVINUX_* | Where-Object { $_.Name -notin $paths } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }
$Exe = (Resolve-Path $Exe).Path
Push-Location (Join-Path $PSScriptRoot '..')   # lvinux.toml is looked for here
try { & $lvinux run $Exe --console $(if ($SeriesS) { 'series-s' } else { 'series-x' }) --execute } finally { Pop-Location }
exit $LASTEXITCODE
