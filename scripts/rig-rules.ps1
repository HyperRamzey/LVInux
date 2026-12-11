# Rules shared by play-rig.ps1, play-gta6-framegen.ps1 and their tests: the card's RTX
# generation as the layer reads it from its name, whether GPU scheduling is on, the one
# frame-generation warning, the card-memory floor, and whether a windowless game process is
# starting or left behind.
#
# nvidia-smi's memory.total is below the card's nominal size: play-rig.ps1 records a 16 GB card
# reporting 16376 MB, and a 12 GB RTX 40/50 card reports about 12282 MB. The reserve is sized for
# a 12 GB card, so the floor is a tolerance under 12 GB, not the exact 12288; a real 8 GB card
# (8192) stays out. 0 means the memory was not read, which stays permissive.
# ASCII only.
$FrameGenMinVramMB = 12000
function Test-FrameGenVram([long]$VramMB) {
    return ($VramMB -eq 0 -or $VramMB -ge $FrameGenMinVramMB)
}

# An NVIDIA RTX card's generation, read from its name as the layer reads it (lvinux-gpu,
# streamline::rtx_generation): the GeForce series of the same architecture (20 Turing, 30
# Ampere, 40 Ada, 50 Blackwell). 0: no RTX name. The workstation cards are named apart and
# their numbers say nothing of the generation: "Quadro RTX 6000" is Turing, "NVIDIA RTX A4000"
# Ampere, "NVIDIA RTX PRO 6000 Blackwell" Blackwell. A GeForce card's number is the four digits
# after RTX, past a mark the notice's font may leave out ("RTX(TM) 5080", #1028).
function Get-RtxGeneration([string]$Name) {
    if (-not $Name) { return 0 }
    $words = @(($Name.ToUpperInvariant() -replace '[^A-Z0-9]', ' ') -split '\s+' | Where-Object { $_ })
    $at = -1
    for ($i = 0; $i -lt $words.Count; $i++) { if ($words[$i].StartsWith('RTX')) { $at = $i; break } }
    if ($at -lt 0) { return 0 }
    $next = if ($at + 1 -lt $words.Count) { $words[$at + 1] } else { '' }
    if ($next -eq 'PRO' -or $words -contains 'BLACKWELL') { return 50 }
    if ($words -contains 'ADA') { return 40 }
    if ($next -match '^A\d') { return 30 }
    $m = [regex]::Match(($words -join ' '), 'RTX\s*(?:TM\s*|R\s*)?(\d{4})(?!\d)')
    if (-not $m.Success) { return 0 }
    if ($words -contains 'QUADRO') { return 20 }
    # Truncate like Rust's integer division: [int]4070 / 100 would round 40.7 to 41.
    return [int][math]::Floor([int]$m.Groups[1].Value / 100)
}

# GPU scheduling (HAGS): HwSchMode 2 is on, anything else off. The value is absent on some
# machines; Windows 11 then runs it on by default, as play-gta6-framegen.ps1 already assumed
# and play-rig.ps1 now agrees. $HwSchMode is untyped so an absent value stays $null.
function Test-HagsOn($HwSchMode, [int]$Build) {
    if ($null -eq $HwSchMode) { return ($Build -ge 22000) }
    return ([int]$HwSchMode -eq 2)
}

# The one line to show when frame generation was asked for but GPU scheduling is off; nothing
# when it was not asked for (mode 2 runs without it) or when scheduling is on.
function Get-FrameGenHagsNotice([bool]$FrameGen, [bool]$HagsOn) {
    if ($FrameGen -and -not $HagsOn) {
        return 'Hardware-accelerated GPU scheduling is off: frame generation will not work until it is on.'
    }
    return $null
}

# A `play` start has no window while its own `preload` child runs (minutes on a first time) and
# for a while after it (the window gap). A game without a window younger than this, or with a
# live preload/warm child, is still starting, not left behind: a second launcher must never
# offer to end a healthy start. The F1 menu's SAVE AND RESTART leftover is older than this.
$GameStartGraceSeconds = 180
function Test-GameLeftBehind([bool]$HasWindow, [double]$AgeSeconds, [bool]$HasPreloadChild) {
    if ($HasWindow) { return $false }
    if ($HasPreloadChild) { return $false }
    return ($AgeSeconds -ge $GameStartGraceSeconds)
}
