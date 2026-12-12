# LVInux

**LVInux** runs an Xbox Series title's own executable **natively on Windows**,
from files **you** supply: no emulation. The game's console calls are bound to
this compatibility layer and its RDNA2 shaders are translated to DXIL for your
PC GPU. It is a fork of [VIctory](https://github.com/Marvisak/VIctory), tuned
for **NVIDIA RTX** cards and for running under **Linux + Wine/Proton**.

> **Status of this working tree (2026-12-12): not tested.** Everything described
> below is implemented statically; this tree has not been run — no game session,
> no benchmark, no GPU measurement. The last measured numbers in this README come
> from earlier builds on a different setup. This fork is tuned for **Linux + an
> RTX 50-series card** running the title through Wine/Proton (vkd3d-proton,
> Streamline, NVIDIA's driver), and **no actual tuning has been done yet** — the
> full tuning surface is recorded in
> [docs/env-options.md](docs/env-options.md).

> **This repository contains no game files, code or assets.** You need your
> own legally obtained copy of the title. It is not affiliated with or endorsed
> by the title's developer or publisher, nor by NVIDIA. See
> [docs/asset-policy.md](docs/asset-policy.md).

## What you get

- **Ray tracing on your GPU.** The title's ray tracing runs on host DXR 1.1
  acceleration structures, with its inline ray queries translated to DXIL; with
  ray tracing off, an estimate of indirect light and reflections stands in.
  Also on the Linux/Wine side: [docs/linux-proton.md](docs/linux-proton.md).
- **DLSS Super Resolution and DLSS frame generation**, from 2x up to six
  frames shown for each one rendered, switchable while playing. DLSS Ray
  Reconstruction stands in for Super Resolution where the title's own
  G-buffer guides exist (`LVINUX_RR`).
- **AMD FSR 3 frame generation** for cards without DLSS frame generation.
- **The picture fixed, not just the speed**: menus and subtitles on Series S,
  an intro video without flicker, faces that move, black blobs caught in the
  shader, white hazy rooms tamed, water without dark tiles. View and effects
  options: first person, the aim vignette off, the lens flare off.
- **HDR10 presentation** when your display is in HDR, including the display's
  own calibration on KDE Wayland, at the display's paper white.
- **The F1 settings menu and the F3 stats panel** in every build: DLSS and
  frame generation, frame rate cap, water light, texture detail, and the main
  speed switches.
- **NVIDIA-side fixes**: descriptor slots so draws are not skipped, memory
  compares moved to the card, the title's own 30 fps cap lifted.
- **One command to play**, and nothing of NVIDIA's or AMD's bundled: their
  files are fetched from them, on request, at the first start.

The full provenance — which project each incorporated mechanism came from, and
the record of the December 2026 waves — is in
[docs/history.md](docs/history.md) and
[docs/tricks-and-sources.md](docs/tricks-and-sources.md).

## Frame generation: what your card supports

| Your card | Frame generation | Limits |
| --- | --- | --- |
| GeForce RTX 40 and RTX 50 | **DLSS frame generation** | 2x on RTX 40; more than 2x (up to 6x) needs an RTX 50 |
| GeForce RTX 20 and RTX 30 | **AMD FSR 3 frame generation**, or **DLSS multi frame generation (MFG) through the [MFG Unlocker](https://github.com/dashdogy/MFG-Unlocker) mod** (F1, MFG UNLOCKER; see [docs/running.md](docs/running.md#mfg-unlocker)) | FSR 3: **2x at most**. MFG Unlocker: a third-party mod, not made or supported by NVIDIA or by this fork; NVIDIA itself offers DLSS frame generation only on RTX 40 and later. DLSS upscaling works on these cards either way, so the Series X profile is fine |
| Other cards (no DLSS) | **None** | FSR 3 frame generation needs DLSS upscaling on, on both consoles |

- **At every start the game tells you** which one your card runs, and why
  not if it can't, at the top of the picture for the first 30 seconds (and
  in the console window).
- **F1 menu, FRAME GEN TYPE**: AUTO (DLSS where the card has it, else FSR 3),
  DLSS, or FSR 3 (also on an RTX 40/50, if you prefer it). FRAME GENERATION
  switches it off or on.
- FSR 3 needs DLSS upscaling on, on both consoles (so does a Series S picture
  other than 1280x720; with DLSS off the start says what was turned off).
- FSR 3 needs AMD's FidelityFX DLLs (`amd_fidelityfx_loader_dx12.dll` and
  `amd_fidelityfx_framegeneration_dx12.dll`, about 30 MB). They are AMD's and
  not part of this program. On a card without DLSS frame generation (or with
  FSR 3 chosen in F1) the first start of `lvinux.exe` asks once whether to
  download them from AMD's own GitHub (the FidelityFX SDK);
  `lvinux.exe get-fsr` does it later, and `Get-AMD-FSR.cmd` does it for the
  script launcher. Each file is checked against the copy this fork was tested
  with, and only loaded with AMD's valid signature. A `fidelityfx` folder next
  to `lvinux.exe`, or `LVINUX_FIDELITYFX_DIR`, works too.

## Quick start

1. Download `lvinux.exe` from the
   [latest release](https://github.com/HyperRamzey/LVInux/releases/latest).
2. Put it into the folder of **your own dump** of the title's Xbox Series
   build v1.0.2.1, next to `game_scarlett_master.exe`.
3. Double-click it. Windows may say the publisher is unknown (the file is not
   signed): "More info", then "Run anyway".

The first start asks once whether to download NVIDIA's DLSS and frame
generation files (about 70 MB) from NVIDIA's own GitHub; on Windows 10 it also
offers Microsoft's newer Direct3D 12 runtime, which its own stops short of what
the translated shaders need. Both are optional to fetch there and then, and
nothing of either is bundled with this repository. Settings, saves, caches and
logs live under `%LOCALAPPDATA%\lvinux`; `LVINUX_HOME` moves them to another
drive.

**You need** Windows 10 or 11 (x64), a CPU with AVX2, 32 GB of RAM, an SSD,
and an NVIDIA GeForce RTX card with a recent driver. **Building it yourself**
needs Rust and the Visual Studio Build Tools; the full instructions, the Steam
set-up for controller support, the launcher's options and the first start in
detail are in [docs/running.md](docs/running.md).

## In the game

**F1** opens the settings menu; **F3** the stats panel (frame rate, frame
generation, draws, GPU and memory numbers). **F8** toggles vehicle camera
auto-centering, **F9** mouse capture, and `[` / `]` step mouse sensitivity.
CONTROLS in F1 picks Auto, Keyboard, Gamepad or DualSense (Native); native 1:1
mouse aiming and keyboard controls are on by default (`LVINUX_NATIVE_MOUSE=1`).
Every control, pad, and tuning switch is detailed in
[docs/running.md](docs/running.md#in-the-game).

## Where it stands

The numbers below are from earlier builds of this fork on a Windows 11 PC. The
current working tree (2026-12-12) targets Linux + an RTX 50-series card and is
not tested — it is tuned without actual tuning done; do not read the table as a
description of this tree.

Tested on one PC: Windows 11, Ryzen 7 9800X3D, 64 GB RAM, **GeForce RTX 5070
12 GB**; the title's Xbox Series build v1.0.2.1, Series X profile, 2560x1440
output, DLSS Quality. Frame rates are the layer's own count, in the opening
rooms.

| | |
|---|---|
| Opening rooms | mostly 26-30 frames a second rendered (33-38 ms a frame) |
| Frame generation | 2x to 6x on top of that: by Streamline's own count, exactly 2, 4 and 6 frames shown for each one rendered |
| Device losses, crashes | none in the measured runs |
| Before this base (Series S, 720p to 1080p by DLSS) | 15-17 frames a second in the same rooms |

foxhound's own measurements, on an RTX 4070 SUPER, are in its README.

What is known to be wrong:

- **Ray tracing runs, but it is the wall.** `LVINUX_HW_RT=1` keeps the title's
  ray tracing on host DXR 1.1 acceleration structures (its own structure
  builder is bypassed). In the measured 1440p frame it cost about 180 ms of GPU
  time, dominated by one translated program, `ReconstructRaymarchClassifiedFull`
  (~55 ms mean, 98 ms late, 124 ms max); bringing that frame under 33 ms is what
  the current work targets. With ray tracing off, an estimate stands in for
  indirect light and reflections.
- **Frame generation needs room in the card's memory.** With frame generation
  on from the start the launcher holds a fifth of the budget back, so a few
  more textures can come late. Switched on from the menu on a full 12 GB card
  it can still say that memory is past the budget; it then runs, perhaps
  unevenly.
- **Frames are only generated while the game's window has the focus**, and
  about a second passes after a change before they come.
- **The first run of every new build stutters** while the driver compiles
  pipelines; `-Preload` makes them ahead.
- "SAVE AND RESTART NOW" can leave the old game's process behind without a
  window; it goes when the PC restarts.
- What foxhound lists as wrong (the heat-haze pass left out, hitches in
  cutscenes) applies here too.

## Settings

The complete record is [docs/env-options.md](docs/env-options.md): every
`LVINUX_*` switch in the tree, its default, the exact strings it accepts,
whether it is read once or can change mid-run, and the file:line that reads it.
The F1 menu exposes the curated subset and saves it to `lvinux-settings.txt`.

Where to start: ray tracing `LVINUX_HW_RT` and `LVINUX_HW_RT_*`, the
acceleration-structure memory switches `LVINUX_AS_DEMOTE`, `LVINUX_AS_IDLE_SECS`,
`LVINUX_AS_SIZE_BATCH`; frame generation `LVINUX_FRAMEGEN_X`,
`LVINUX_DLSS_PRESET`, ray reconstruction `LVINUX_RR` and `LVINUX_RR_PRESET`;
HDR `LVINUX_HDR`; memory `LVINUX_TEXTURE_DETAIL`, `LVINUX_CARD_GOVERNOR`,
`LVINUX_MAX_TEX_DIM`, `LVINUX_LARGE_TEXTURE_FIRST`; texture sharpness
`LVINUX_MIP_BIAS`; the picture `LVINUX_FIRST_PERSON`, `LVINUX_NO_AIM_VIGNETTE`,
`LVINUX_NO_LENS_FLARE`, `LVINUX_RAY_TRACING`; streaming
`LVINUX_DSTORAGE_PREFETCH_MB`; translation `LVINUX_TRANSLATOR`, `LVINUX_DXIL`;
diagnostics `LVINUX_CARD_TIME`, `LVINUX_DENOISE_CENSUS`,
`LVINUX_FRAME_SAMPLES`.

## If something goes wrong

Attach **both** logs from the run that went wrong: the play log (the newest
`lvinux-nvidia-*.log` under `%LOCALAPPDATA%\lvinux\logs\`; the window shows its
path at the start, on the line `Log: ...`) and the crash log
(`%LOCALAPPDATA%\LVInux\data\7952987A\crashes.log`, plus the newest
`*.crash.log` in `temp\` beside it). Say which GPU, Windows version and release
you used. Many errors already have an answer in
[docs/troubleshooting.md](docs/troubleshooting.md); if loading a scene closes
the game, see the
[memory troubleshooting guide](docs/windows-memory.md).

## Documentation

- [Running LVInux in full](docs/running.md): requirements, first start,
  controls, building from source, Steam, launcher options.
- [History and the December 2026 waves](docs/history.md): where this fork came
  from and what each wave added.
- [Tricks and sources](docs/tricks-and-sources.md): every incorporated
  mechanism, its source commit and file, and what was read but not taken.
- [Settings: every switch](docs/env-options.md).
- [Architecture](docs/architecture.md), [findings](docs/findings.md),
  [optimizations](docs/optimizations.md), [roadmap](docs/roadmap.md).
- [DLSS and frame generation](docs/dlss.md), [HDR](docs/hdr.md),
  [ray tracing and the light estimate](docs/fork-ray-tracing.md),
  [audio](docs/audio.md),
  [unified memory classes](docs/unified-memory-classes.md):
  copy-back by memory class (opt-in switches that skip copying back what the
  title does not read).
- [Linux and Proton](docs/linux-proton.md),
  [troubleshooting](docs/troubleshooting.md),
  [crash addresses](docs/crash-addresses.md),
  [asset policy](docs/asset-policy.md),
  [foxhound's own README](docs/README-foxhound.md).

## Credits

A tree of other people's work with a little on top; the history is kept, and
[docs/history.md](docs/history.md) records what came from where.

- **[foxhound](https://github.com/readmet3xt-lab/foxhound)** by
  readmet3xt-lab: the base of this fork since 2026-11-26, and through it
  **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors: the loader, the runtime services, the Direct3D 12 back end and
  the shader recompiler.
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)**,
  **[avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX)**,
  **[codec-d/cool_fox](https://github.com/codec-d/cool_fox)**,
  **[DexNom/VIctory](https://github.com/DexNom/VIctory)**,
  **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**
  and the others foxhound's README names.
- The **vodka** (GPL-3.0-or-later), **bogdy** (GPL-3.0), **MiniXS** and
  **Gimmzy** larp forks: the sampler mip bias, the card-memory governor and
  streamed mip ceiling, the driver shader-cache trim, the Opus decode pool,
  pipeline dedup and prewarm, the first-person view, the ray-tracing quality
  mode and the DirectStorage prefetch. **sov87's larp-weather-fix**
  (GPL-3.0-or-later), **ZiZc3's VI-Patch** and the shader-heap `nv-profile`
  command as Darner ports them (GPL-3.0), and VIctory-xmem's `HWRT DEMOTE` and
  Tommie Hansen's wave-size batching are in the same tree. `LVINUX_MIP_BIAS=auto` follows the formula in NVIDIA's DLSS
  Programming Guide 3.5.
- Everyone who sent pull requests to this fork before the move; that work is
  in the history.
- Testing save sharing (F1 > EXPORT SAVE / IMPORT SAVE) with their own saves, in
  [discussion #520](https://github.com/trustno1-coder/VIctory-NVIDIA/discussions/520):
  [DueTonight](https://github.com/DueTonight) and
  [mikan123pro](https://github.com/mikan123pro).
- NVIDIA Streamline, DLSS and Reflex are NVIDIA's; they are loaded at run time
  from a folder you supply. AMD's FidelityFX is AMD's, likewise.
- Much of this fork's code was written with
  [Claude Code](https://claude.com/claude-code).

## License

GPL-3.0-or-later, as LVInux and foxhound. See [LICENSE](LICENSE); the one file
that is not covered is named in [docs/asset-policy.md](docs/asset-policy.md).
