# LVInux

> **Reporting a problem?** Please attach **both** logs from the run that went
> wrong. Without them we can only guess. Paste `%LOCALAPPDATA%` into the address
> bar of File Explorer for the default paths below. With `LVINUX_HOME` set,
> look for `logs` there. `lvinux.exe config` shows the active `data_dir` for crash logs.
>
> 1. **The play log**, in `%LOCALAPPDATA%\lvinux\logs\`: the newest
>    `lvinux-nvidia-play-<date>-<time>-<number>.log` (from `lvinux.exe`) or
>    `lvinux-nvidia-<date>-<time>.log` (from the script launcher). The window
>    shows its path at the start, on the line `Log: ...`.
> 2. **The crash log**: `%LOCALAPPDATA%\LVInux\data\7952987A\crashes.log`, and,
>    if there is one from that run, the newest `lvinux-<date>-<time>-<number>.crash.log`
>    in `%LOCALAPPDATA%\LVInux\data\7952987A\temp\`.
>
> Also say which GPU, Windows version (10 or 11) and release you used.
>
> Many errors already have an answer in
> [docs/troubleshooting.md](docs/troubleshooting.md): look there first.

> **Status of this working tree (2026-12-11): not tested.** Everything described
> below is implemented statically; this tree has not been run — no game session,
> no benchmark, no GPU measurement. The last measured numbers in this README come
> from earlier builds on a different setup. This fork is tuned for **Linux + an
> RTX 50-series card** running the title through Wine/Proton (vkd3d-proton,
> Streamline, NVIDIA's driver), and **no actual tuning has been done yet** — the
> full tuning surface is recorded in
> [docs/env-options.md](docs/env-options.md).

## Frame generation: what your card supports

| Your card | Frame generation | Limits |
| --- | --- | --- |
| GeForce RTX 40 and RTX 50 | **DLSS frame generation** | 2x on RTX 40; more than 2x (up to 6x) needs an RTX 50 |
| GeForce RTX 20 and RTX 30 | **AMD FSR 3 frame generation**, or **DLSS multi frame generation (MFG) through the [MFG Unlocker](https://github.com/dashdogy/MFG-Unlocker) mod** (F1, MFG UNLOCKER; see [below](#mfg-unlocker)) | FSR 3: **2x at most**. MFG Unlocker: a third-party mod, not made or supported by NVIDIA or by this fork; NVIDIA itself offers DLSS frame generation only on RTX 40 and later. DLSS upscaling works on these cards either way, so the Series X profile is fine |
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

## Quick start: how to run it

**The easy way: one file, nothing to build**

1. Download `lvinux.exe` from the
   [latest release](https://github.com/HyperRamzey/LVInux/releases/latest).
2. Put it into the folder of **your own dump** of the title's Xbox Series
   build v1.0.2.1, next to `game_scarlett_master.exe`.
3. Double-click it. Windows may say the publisher is unknown (the file is not
   signed): "More info", then "Run anyway".

Prompts follow the F1 settings only, nothing is detected: Xbox button prompts
by default, keyboard keys when CONTROLS is KEYBOARD or MOUSE AND KEYBOARD is on.
Animated hold prompts keep their original icons. A custom mouse-and-keyboard
bindings file keeps the gamepad pictures.

- The first start asks once whether to download NVIDIA's DLSS and frame
  generation files (about 70 MB) from NVIDIA's own GitHub. They are NVIDIA's
  and are not part of this program; say no and the game still runs, with its
  own upscaling and no frame generation.
- Settings, saves, caches, logs and NVIDIA's and AMD's files are kept under
  `%LOCALAPPDATA%\lvinux`. The one exception is on Windows 10. Its own Direct3D 12
  stops at shader model 6.5, and the game's translated shaders need 6.6. Without
  6.6 the game shows a black screen and closes within seconds. So the first start
  there offers to fetch Microsoft's newer Direct3D 12 runtime (the D3D12 Agility
  SDK, `D3D12Core.dll`, about 22 MB from nuget.org). It goes into a `D3D12`
  folder beside `lvinux.exe`. `lvinux.exe get-d3d12` does the same by hand,
  `Get-D3D12.cmd` does it for a build of your own (into `target\release\D3D12`),
  and `scripts\play-foxhound.ps1` (with `play-nvidia.ps1` and `PLAY_FRAMEGEN.cmd`)
  runs it when that folder is missing and no device runs shader model 6.6.
  The file is checked against Microsoft's signature and the tested SHA-256.
  Windows 11 keeps using its own runtime. A `D3D12` folder that is already
  there, for example from a repack or another guide (1.618, 1.620), is used
  at the version of its `D3D12Core.dll`. Before v2026.11.27.6 that version
  had to be 1.614, or Windows refused Direct3D 12 with `0x887E0003` (the
  fix in .4 and .5 did not take effect).
- To use another drive, set `$env:LVINUX_HOME = 'E:\LVInux Data'` in
  PowerShell, then run `.\lvinux.exe config` in that window to check the cache
  and save directories. For future launches, run `setx LVINUX_HOME "E:\LVInux Data"`
  and open a fresh terminal from Start. Use an absolute path outside the repository.
  LVInux creates missing directories. Existing files stay in their original location.
  To keep using existing saves, copy the `data` folder with the game closed or
  point `LVINUX_DATA_DIR` at the existing folder.
- `LVINUX_CACHE_DIR` and `LVINUX_DATA_DIR` each override the corresponding
  `[paths]` entry in `lvinux.toml`. Those entries take precedence over the
  `cache` and `data` defaults under `LVINUX_HOME`. The Pareto launcher uses
  `cache-pareto` unless `LVINUX_CACHE_DIR` is set. GPU drivers and third-party
  SDKs manage their own internal caches separately.
- You need Windows 10 or 11, 32 GB of RAM or more, an SSD and an NVIDIA
  GeForce RTX card with a recent driver. This repository and its releases
  contain no game files.
- **The first start of each new version makes every shader first.** A new
  `lvinux.exe`, with DLSS frame generation on, runs at about 14 fps on its first
  start and normally from then on. So the first start translates and builds
  every shader before the game's first frame, says so on the console, and then
  plays at the usual frame rate. It takes a while, and it doesn't happen again
  for that version (a mark is kept in `%LOCALAPPDATA%\lvinux\warmed`). The
  older behaviour, play ten seconds and start the game again, is still there:
  `--set LVINUX_WARMUP_RESTART=10`.
- <a id="mfg-unlocker"></a>**RTX 20 and 30 cards: DLSS multi frame generation
  (MFG) works through the [MFG Unlocker](https://github.com/dashdogy/MFG-Unlocker)
  mod.** The fork supports loading it, but the mod is someone else's: it is not
  made or supported by NVIDIA (whose DLSS frame generation is for RTX 40 and
  later) or by this fork, and we have not tested it on an RTX 20 or 30
  ourselves. It is an option, off by default: **F1, MFG UNLOCKER, ON**, then
  restart. On, the next start
  downloads it by itself from the mod's own GitHub release (v1.7.2, about 5 MB,
  checked against the SHA-256 its author published) into
  `%LOCALAPPDATA%\lvinux\mfg-unlocker`, and every start loads it. Nothing is
  renamed or copied. The script launcher loads it too
  (`scripts\play-foxhound.ps1`, and Steam through it): before, only
  `lvinux play` did, so a start from the script carried the switch and no mod.
  What it unlocks is DLSS frame generation, so **DLSS has to be on and FRAME
  GENERATION at 2X or more**; with frame generation off, or FSR 3 picked, the
  mod is left out rather than loaded for nothing, and the start says so.
  Generated frames appear only in the game itself, with its window focused —
  not on the title screen or while loading. The start's notice then reads
  `FRAME GEN: DLSS, UNLOCKED BY A MOD`. On an RTX 20 or 30 the first start also asks once (No unless
  you type y). `lvinux.exe get-mfg` downloads it by hand. The mod writes its own
  `RTXMFG-...` logs and settings beside `lvinux.exe`, and Backspace opens its
  menu. The start's notice says "UNLOCKED BY A MOD" and the log says it was
  loaded. If the game crashes or frame generation fails, turn it off in F1 (or
  add `LVINUX_MFG_UNLOCKER=` to `%LOCALAPPDATA%\lvinux\lvinux-settings.txt`).
  FSR 3 frame generation (2x) is the fully supported way on those cards. A
  `winmm.dll` copy of the mod beside `lvinux.exe` still works too.
- RTX 20 and 30 cards can also run
  [DLSS Enabler](https://www.nexusmods.com/site/mods/757) (not ours either;
  tried on an RTX 2080 with the script launcher): frame generation from 2x to
  6x by Streamline's count. It takes four steps of set-up and has known faults,
  in [docs/dlss.md](docs/dlss.md#rtx-20-and-30-cards-dlss-enabler-a-mod-not-ours).

**Choosing a GPU on a PC with more than one**

If LVInux picks a different GPU than you intended, open PowerShell in the
folder containing `lvinux.exe`. Set `LVINUX_ADAPTER` and launch from the same
window.

```powershell
$env:LVINUX_ADAPTER = 'RTX 5070 Ti'
.\lvinux.exe
```

Replace `RTX 5070 Ti` with a distinctive part of your GPU's name. LVInux
uses the first hardware adapter whose name contains that text, ignoring case.
If no name matches, it uses its default selection. Check the `adapter` field
on the `host device on the card` line in the play log to see which GPU it chose.

**In the game**

In F1, **CONTROLS** selects Auto, Keyboard, Gamepad, or DualSense (Native). Save and restart to apply it. Auto keeps the mixed input behavior. Keyboard uses keyboard gamepad emulation. Mouse capture remains a separate setting for Auto and Keyboard. Gamepad accepts XInput and uses native Sony HID when XInput is unavailable. DualSense (Native) reads the original DualSense and DualSense Edge over USB or Bluetooth, even if a virtual XInput pad is present.

- **F1** brings up the settings menu (arrow keys + Enter, or mouse hover,
  left-click `<`/`>`/actions, right-click back/close, and scroll wheel): DLSS,
  frame generation, frame rate cap, `VEHICLE AUTO-CENTER`, and more.
- For controller navigation in F1, set `LVINUX_MENU_PAD=menu` before
  launch. Open F1 with the keyboard or a spare controller button mapped
  to F1 in your input software. On the physical pad in slot 0, D-pad
  up/down picks a row, left/right changes its value, A (Cross) activates it
  and B (Circle) goes back. Select **STATS PANEL (F3)** to toggle F3.
- To also open or close F1 with L3+R3, use `LVINUX_MENU_PAD=1`. Press the
  two sticks within 250 ms of each other while they overlap. Release both
  to rearm. When the game uses that pad, both clicks reach it on their original samples,
  so this shortcut can also trigger a game binding. Use `menu` with a
  dedicated F1 binding if the game uses that combination.
- Controller navigation is off by default. It takes only fresh navigation
  presses while F1 is open, focused and has no controller toggle pending.
  A consumed press stays held back until release or focus loss. In the
  background the full pad passes through. Other controller slots, analog
  sticks and triggers pass through.
- In mouse and keyboard mode, the menu can still read the slot-zero XInput
  pad while the game keeps its keyboard and mouse input. In **Key Bindings**,
  select a row with A, then press the keyboard key or mouse button to assign.
  B cancels a pending assignment or returns to Settings.
- **F3** shows the stats panel (frame rate, frame generation, draws, GPU and
  memory numbers).
- **Pads**: Xbox (XInput) pads, PlayStation 4 and 5 pads, and generic HID
  pads (DirectInput pads), such as the no-name USB pads sold as "PC
  Controller" or "USB Gamepad" (tested with a DragonRise "PC Controller",
  0079:0126). An Xbox pad, while one is connected, is read instead of them.
  Generic pads do not rumble. Their buttons follow the PlayStation
  look-alike layout (Logitech and Nintendo pads get those makers' usual
  numbering, not tested here). A flight stick or a wheel is read as a pad
  too; if one moves the camera by itself, turn generic pads off (below). If
  yours comes out wrong, run `lvinux.exe pads` in a command prompt and
  press each button: it shows the number each one sends. Then add a line
  `LVINUX_PAD_BUTTONS=` to `%LOCALAPPDATA%\lvinux\lvinux-settings.txt`,
  with the numbers for A,B,X,Y,LB,RB,LT,RT,View,Menu,LS,RS (A is the bottom
  button). The default is `LVINUX_PAD_BUTTONS=3,2,4,1,5,6,7,8,9,10,11,12`.
  `LVINUX_GENERIC_PADS=0` turns generic pads off (`LVINUX_DUALSENSE=0`
  turns off only the PlayStation pads).
- **F8** toggles vehicle camera auto-center bypass live (bypassed by default;
  `LVINUX_VEHICLE_AUTO_CENTER=1` or **F1 > VEHICLE AUTO-CENTER** re-enables it).
- **F9** manually toggles mouse cursor capture; **`[`** / **`]`** step mouse
  sensitivity down/up by 15%.
- **Native 1:1 mouse aiming & keyboard controls** (`LVINUX_NATIVE_MOUSE=1` by
  default; `=0` falls back to `LVINUX_MOUSE_CAPTURE`):
  - **Camera & menus**: raw mouse deltas drive 1:1 camera radians with native
    ADS/zoom scaling, and automatically release/restore the cursor on the Pause
    menu, Map, Shop/Modal UI, and the **F1** overlay (click back in to re-lock
    without firing or aiming).
  - **World Map (`LVINUX_MENU_MOUSE=1` by default)**: drag with `LMB` (past
    4 px threshold) or `MMB` for 1:1 cursor-anchored panning, `LMB` click =
    `A` (select / waypoint), `MMB` click = `X`, `RMB` = `B` (back), wheel =
    native cursor-pivot zoom in/out, `Mouse4`/`Mouse5` = `LB`/`RB` tabs.
  - **In-game menus (`LVINUX_MENU_MOUSE=1` by default)**: hover mouse to
    select menu items, `LMB` = `A` (select), `RMB` = `B` (back), scroll wheel =
    fast D-pad `Up` / `Down`, `Mouse4`/`Mouse5` = `LB` / `RB` tabs.
  - **On foot / aircraft**: `WASD` move/pitch, `LMB` = RT (fire), `RMB` = LT
    (aim), `MMB` / `H` / `Ctrl` = R3, `Shift` / `F` = L3, `Space` / `Enter` = A,
    `R` / `Backspace` = B, `X` / `Y`, `Q` = LB, `E` = RB, `Esc` = Menu,
    `Tab` = View, Arrow keys = D-pad (when no controller is attached, `IJKL` and
    `Z`/`C` also drive the stand-in right stick and triggers).
  - **Radial wheel (`Q`)**: moving the mouse selects sectors; scrolling the
    mouse wheel cycles sub-slot items via `RT` / `LT` (`LVINUX_WHEEL_SCROLL_INVERT=1`
    inverts wheel direction).
  - **Driving (non-aircraft vehicles)**: `W` = RT (throttle), `S` = LT
    (brake/reverse), `A`/`D` steer, `LShift`/`LCtrl` pitch forward/back
    (bikes/boats), `Space` = A, `E` = RB (handbrake), `F` = L3 (horn), `MMB` = R3
    (look behind), and when the radial wheel is closed `RMB` = LB / `LMB` = RB.
  - **Tuning env vars**: `LVINUX_MOUSE_SENS` (default `0.0015`),
    `LVINUX_MOUSE_INVERT_Y=1`, `LVINUX_WHEEL_SENS` (default `0.008`),
    `LVINUX_WHEEL_SCROLL_INVERT=1`, `LVINUX_MAP_DRAG_SENS` (default `2.5`),
    `LVINUX_MAP_DRAG_INVERT=1`, `LVINUX_MENU_MOUSE=0`,
    `LVINUX_VEHICLE_AUTO_CENTER=1`, `LVINUX_NATIVE_MOUSE=0`. With native
    aiming disabled, the existing **F1 > MOUSE AND KEYBOARD** mode uses the
    custom keys and sensitivity in `bindings.ini`.

**Building it yourself instead**

Install [Rust](https://rustup.rs) and the
[Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)
with "Desktop development with C++", then in PowerShell:

```powershell
git clone https://github.com/HyperRamzey/LVInux.git
cd LVInux
.\Get-NVIDIA-DLSS.cmd
powershell -ExecutionPolicy Bypass -File scripts\play-nvidia.ps1 -Exe 'D:\Games\MyDump\game_scarlett_master.exe'
```

Put the path to **your** `game_scarlett_master.exe` in the last line. The
first start builds the layer, which takes a few minutes.

**Starting it through Steam (controller support)**

Steam's *Add a Non-Steam Game* browser lists `.exe` files only, so
`play-foxhound.ps1` cannot be picked there — and a game started outside Steam
gets neither Steam's overlay nor Steam Input, which is what a Stadia controller
needs (over Bluetooth it is a generic HID pad, not XInput, and Steam Input is
what turns it into the virtual Xbox pad the title reads).

`scripts\play-foxhound.exe` is that script as a program Steam takes: it starts
Windows PowerShell with `play-foxhound.ps1` beside it and hands every argument
on, so the launch options are the script's own.

1. Build it once (Rust is needed for this repository anyway):

   ```powershell
   scripts\build-steam-launcher.cmd
   ```

2. Steam, **Games → Add a Non-Steam Game → Browse** → the
   `scripts\play-foxhound.exe` that step 1 built, then **Add Selected
   Programs**. Rename it if you like (right-click, Properties).

3. Right-click it, **Properties → Launch Options**, and put the path of **your
   own** `game_scarlett_master.exe` there — nothing else:

   ```
   "D:\Games\MyDump\game_scarlett_master.exe"
   ```

   A first argument that is not a switch is taken as the title and gets `-Exe`
   in front of it; the script's options work as well, e.g.
   `"D:\Games\MyDump\game_scarlett_master.exe" -FrameGen -Dlss balanced`.
   Or write the same lines into `scripts\play-args.txt` (one argument a line,
   `#` for comments) and leave the launch options empty.

   Switches the script takes through `-More` work here too, as `NAME=VALUE`
   (a hashtable cannot be written on a command line): several of them
   comma-separated, in one argument —
   `-More LVINUX_GAMEPAD_LOG=1,LVINUX_AMBIENT=0.8`. `NAME=` unsets a switch.

4. Controllers: Steam, **Settings → Controller** — turn on **Steam Input for
   Xbox/PlayStation controllers** and **Generic Gamepad Configuration Support**
   (a Stadia controller is a generic pad, so that second one is what makes
   Steam Input answer for it). Start the game from Steam and, in its controller
   settings, pick a gamepad template.

   The game has to be started from Steam for this: Steam Input only reaches a
   game Steam itself started. Pair the controller first (Stadia: hold
   **Stadia** + **Y** until the light flashes; Windows, Settings, Bluetooth),
   and check under Settings → Controller that Steam lists it.

   If nothing answers in the game, start it once with
   `... -More LVINUX_GAMEPAD_LOG=1`: the log
   (`%LOCALAPPDATA%\lvinux\logs`, the file the console names on its `Log:`
   line) then says, per pad slot, which XInput path answered and what the pad
   sent, or that no pad answered it at all.

   **F1's MOUSE AND KEYBOARD (`LVINUX_MNK=1`) turns the pad reader off
   altogether** — the mouse and the keyboard stand in for the pad instead, and
   then neither the Stadia controller nor Steam Input's virtual pad is read.
   For a controller, switch MOUSE AND KEYBOARD off in F1 (the console line
   `mouse/keyboard on: ...` at the start says when it is on).

- The whole chain is what Steam started (its PowerShell, the script,
  `lvinux.exe`, the title), so Steam counts the game as running and keeps its
  overlay and Steam Input on it until the game window closes.
- The F1 menu's saved settings stay where the script keeps them
  (`lvinux-settings.txt` in this folder), because this runs the same script.
- **Release download instead:** if `lvinux.exe` sits in your dump's folder, add
  *that* to Steam with no launch options — started with no arguments it plays
  the title beside it. Its switches are the built-in launcher's own, though,
  and its F1 menu saves to `%LOCALAPPDATA%\lvinux\lvinux-settings.txt`.

Options, requirements in full and the details are under
[How to run it](#how-to-run-it).

LVInux is a fork of [VIctory](https://github.com/Marvisak/VIctory), a
compatibility layer that runs an Xbox Series title natively on Windows from
files **you** supply, tuned for **NVIDIA RTX** cards.

> **This repository contains no game files, code or assets.** You need your
> own legally obtained copy of the title. It is not affiliated with or endorsed
> by the title's developer or publisher, nor by NVIDIA. See
> [docs/asset-policy.md](docs/asset-policy.md).

## Built from many projects, and from running every one of them

This repository did not come from one place, and the base it stands on today
is the end of a long comparison, not the start of the work.
We built, ran and measured many projects on the same NVIDIA PC: Leonida,
[Marvisak's VIctory](https://github.com/Marvisak/VIctory),
[fxceless's fork](https://github.com/fxceless/victory-fork),
[the 7900 XTX fork](https://github.com/avatarmanz/VIctory-7900XTX),
[Belobug's](https://github.com/Belobug/VIctory-Belobug-AMD),
[DexNom's](https://github.com/DexNom/VIctory),
[CGBJ's cool_fox](https://github.com/codec-d/cool_fox), Kelvaroq's, Neptune,
xcl (another layer for the same title) and then
[foxhound](https://github.com/readmet3xt-lab/foxhound). On each we found what
stopped it on an RTX card, fixed or worked around it, measured the result, and
carried what we learned to the next. Every pull request sent here was built
and run on the same card before it was merged. No single project got here
alone, and choosing the base that runs best was only one result of that work.

### What this fork brings

Not one fix but a long line of them: days of work, much of it around the clock,
across every one of those codebases, more than 300 measured runs on the same
RTX PC, and each fault chased towards its cause before the next build. In rendering, in
speed, in the picture and in simply being able to play it:

**Rendering fixes**

- **Draws no longer skipped on NVIDIA.** NVIDIA caps the view heap below what
  the title asks for; thousands of draws a frame were dropped, the screen
  rarely updated and the character jumped from place to place. The pool of
  descriptor slots was reworked until almost none were.
- **Menus, loading screens and subtitles on Series S**, black until then (the
  interface plane laid over the game), and **faces that move** (their network
  carried through as integers): ported from fxceless's pull requests 1189 and
  927 and made to work on this card.
- **The intro video without flicker**: its frames came out of order.
- **Black blobs gone**: a single bad number from a shader, spread by blur and
  the upscaler into patches on faces and in the air, is caught where it is
  written.
- **White, hazy rooms explained and tamed**: the title's ray tracing was
  running with its structure builder off, so every ray missed. Which passes
  can be left out without filling the picture with rainbow glitter was worked
  out pass by pass.
- **The ray-tracing structure builder running on NVIDIA**, on CGBJ's renderer:
  the draws dropped for it went from thousands a frame to one.
- **White-outs with black holes further into the game** followed up in frames
  captured in play: thousands of draws a frame were being dropped there for
  that same missing structure.

**Speed**

- **Memory compares moved to the card**: 11 to about 22 frames a second on the
  base of the time.
- **Settings measured, not guessed**: one switch at a time, on the same scene,
  run after run.
- **The base itself chosen by measurement**: the same rooms went from 15-17
  frames a second to 26-30, at a higher resolution.
- **The 30 frames a second were the title's own frame interval**, not the
  layer's limit: found, and lifted.

**Picture and frames**

- **DLSS in place of the title's upscaler**, with its model and mode to choose.
- **DLSS frame generation with up to six frames shown for each one rendered**,
  switched and changed while playing, without a restart, once it was on at the
  start or made ready with `-FrameGenReady` (foxhound's is 2x, set at the start). By Streamline's own count it shows exactly 2, 4 and 6.
- **Why frame generation showed nothing on a full 12 GB card**, found and
  fixed: the card's memory is now shared out so that it has room.
- **The frame rate at the top left of the picture**: frames rendered a second
  and, with frame generation, frames shown (`FPS: 28.4  FG: 170.4`).

**Playing it**

- **The F1 settings menu**, in every build: DLSS, frame generation, frame rate
  cap, console profile, picture size, the light estimates and the main speed
  switches, saved to `lvinux-settings.txt` and applied at the next start
  ("SAVE AND RESTART NOW" does that for you, "SAVE AND CLOSE GAME" saves and
  closes the game; lines marked LIVE change at once).
- **The F3 stats panel**, in every build: frame rate and frame time, frames
  shown with frame generation, draws, how busy the GPU and the submitting
  thread are, copies, RAM and VRAM. The menu switches it too.
- **Open water without dark blocks.** Two of the title's water light programs
  run on 32-lane cards only in a form that left whole tiles of the sea dark
  (around boats, along shores, under bridges) and cost about 15 ms of the
  card a frame. They are left out there: no blocks and 30 fps instead of 25
  on the first boat ride (RTX 5070), with water that is darker and bluer.
  WATER LIGHT in the menu (`LVINUX_WATER_LIGHT=1`) runs them again.
  `--set LVINUX_WATER_VOLUME_PORTALS=1` separately enables an experimental
  lowering for the volume-portals compute shader on 32-lane hosts. An explicit
  `LVINUX_WAVE_WIDE` setting takes precedence.
- **The screen stays on with a pad in hand.** The title's pad input arrives
  through GameInput's synthetic pad, which the system's activity timer never
  counts, so Windows turned the picture off mid-session on its display
  timeout. A display and sleep request is now held for the whole run
  (`LVINUX_KEEP_AWAKE=0` leaves the power plan alone).
- **One command to play**: the launcher builds the layer the first time and
  applies what the menu saved.
- **`Get-NVIDIA-DLSS.cmd`**: the eight NVIDIA files that are loaded, about
  70 MB, taken out of NVIDIA's 263 MB release without downloading the rest.
  NVIDIA's licence does not let a repository carry them, so they come from
  NVIDIA.

**Tested, not assumed**

- Every pull request sent here was read line by line and, where it touched the
  game, built and run on this card before it was merged: ten so far.

Where each of these is today: this fork's own code in this tree is the F1
menu, the stats panel in every build, the water light switch, frame
generation from 2x to 6x with its live switching and memory handling, the
lifted frame rate cap, the frame rate line, the launcher and the NVIDIA file
fetcher. The foxhound line carries the descriptor slots, the
compares on the card, the interface plane and the face network in its own
form. The black-blob scrub, the graphics card picker and the ray-tracing
builder path are in this repository's history, and come over as this base
turns out to need them.

### LVInux, and the December 2026 wave

LVInux is the new name of this fork. The tree, history and credits are
unchanged; the crates (`lvinux-*`), binaries (`lvinux.exe`), launchers and the
switches (`LVINUX_*`) carry the name, and settings saved under the old name are
not read.

Pulled from the fork builds compared this December, and from the recent fixes
already in the tree:

- **Constant-table clamp, from the CNF-Larp builds.** Each translated program's
  constant table now starts where its instructions end: on the hot raymarch
  program (`ReconstructRaymarchClassifiedFull`, d9978) the table falls from
  18,368 to **632 bytes per thread (29.06x)** and its container from 91,352 to
  **64,744 bytes**, so its reads land in the post-code pool. The play profile
  turns it on; `LVINUX_CODE_TABLE_AFTER=0` turns it off for an A/B. Four new
  tests; removing the length guard turns two red.
- **Texture detail drop, for 12 GB cards.** F1's **TEXTURE DETAIL** (or
  `LVINUX_TEXTURE_DETAIL=1`/`2`) starts host copies of streamed textures one or
  two mip levels below the level the title's view chose, cutting both the bytes
  a copy reads and the VRAM it holds. Targets, volumes, MSAA, slice arrays and
  one-level chains are never cut, and the log counts the MB not copied. Six
  tests; sabotage turns five red.
- **Per-program card time.** `LVINUX_CARD_TIME=1` stamps GPU time by work kind
  (dispatch end included) - that is how d9978 was identified as the frame's
  wall - and the start prints a one-line runner report.
- **Already in this base:** the paired-program lowering (work in progress, off
  by default), the NaN-scrub fixes in the shader translator, and the
  DirectStorage slow-request histogram (default off).

The comparison and the measurement behind each are in
[docs/optimizations.md](docs/optimizations.md); the run matrix is its section 10.

### The 2026-12-08 – 2026-12-10 static wave — implemented, not tested

This tree adds one more static wave on top of the two above:

- **Ray tracing, four more levers (three off by default).** Enhanced barriers are
  used only where the device reports support and are on unless
  `LVINUX_HW_RT_ENHANCED_BARRIERS=0`; a full-content rehydrate cache
  serves an identical BVH rebuild from byte-verified stored materials instead of
  rebuilding it (`LVINUX_HW_RT_REHYDRATE_FULL`); modules containing a lifted
  `RayQuery` can be stamped SM 6.9 / DXIL 1.9 and allocated with
  `dx.op.allocateRayQuery2(constRayFlags, ALLOW_OPACITY_MICROMAPS)` on a DXR 1.2
  host whose loaded `dxil.dll` validator accepts DXIL 1.9 (`LVINUX_HW_RT_OMM_SM69`;
  Wine skips the validator probe; the route only - the per-triangle opacity data
  does not exist in the title's build path); and a report-only denoise census
  names the title's compute/denoiser pipelines, their dimensions and roots
  (`LVINUX_DENOISE_CENSUS`).
- **HDR told the truth.** The display query answers HDR only when the layer has
  actually applied an HDR10 space, and the chain's own outcome overrides the
  display prediction once the first HDR10 present has happened; a refused apply
  is no longer remembered as success; and a composer failure no longer drops a
  PQ present to SDR - the base plane's colour-space word is carried through
  every fallback. A zero-plane present can no longer show the previous scene as
  a ghost frame.
- **Shader translator.** A guarded non-last pixel export now discards behind its
  guard instead of letting one lane kill its neighbours (mixed-quad fixture); the
  call-index check is bounds-checked; the operandless-VOP and shl-add paths keep
  their pinned behaviour.
- **Host.** Meter state moved into `host/meter.rs` (a pure move, verified by
  reconstruction); empty-list submits are skipped with their accounting when
  `LVINUX_EMPTY_SUBMIT=1` (off by default); the host/present queue nits from the
  review wave are closed.
- **Card guard, phase 1** (ported from Darner D1 — `tyr0nsur/Darner`,
  GPL-3.0-or-later, `crates/darner-gpu/src/pool.rs` and `resource/park.rs`,
  fetched 2026-12-10). `room` weighs DXGI's figure against the line once a
  pass, but a pass may upload hundreds of megabytes while the figure lags it;
  the guard keeps the card's use at or under a target a margin below the
  budget. `LVINUX_CARD_GUARD=1` (off by default) lowers the room line to the
  target and admits the card copies against it; the arithmetic is unit-tested
  (20 tests), and the park moves that give it full effect are phase 2.
- **Already committed in this branch's recent waves:** the AS pool, lease trim,
  heap feed, mapping burst and switch audit; map-run batching and Reflex sleep
  (`LVINUX_MAP_RUNS`, `LVINUX_REFLEX_SLEEP`); fresh descriptor slots
  (`LVINUX_FRESH_SLOTS`); skip-unchanged-BLAS (`LVINUX_SKIP_UNCHANGED_BLAS`,
  off); the hardware-RT artefact wave
  (late-read, drain, fresh BLAS, EDGE counters, heap mailbox, tripwire); the
  driver crash on close; VRAM headroom; the CNF-Larp constant-table clamp; the
  texture-detail drop; and per-program card time.
- **The remaining Dec 9-10 lanes, named here.** A released texture's slots are
  nulled two seconds after release, so a stale read cannot sample it
  (`LVINUX_SLOT_NULL_RELEASED`, on unless `0`; `descriptor/released.rs:31`).
  Each copy's index-heap span is kept current as slots change instead of
  re-joining every pass (`LVINUX_INDEX_HEAP_SPANS=1`, off; `draw.rs:1151`).
  Fixed-function state calls that repeat in the same list epoch are skipped -
  21.8% of the calls in the source capture (`LVINUX_FF_DEDUPE`, on;
  `draw.rs:766-772`). BCPack's interior-payload rounds run fused on AVX2,
  byte-identical to the scalar authority (`LVINUX_BCPACK_SCALAR=1` turns AVX2
  off; on where AVX2). The display calibration is written as HDR10 metadata
  with the colour space on a present (`LVINUX_HDR_METADATA`, on unless `0`;
  `host/hdr.rs:940-984`). The title's LOD distance can be scaled, small
  geometry culled earlier and vehicles given a LOD bias (`LVINUX_LOD_SCALE`,
  `LVINUX_SMALL_CULL`, `LVINUX_VEHICLE_LOD_BIAS`, all off; `loader/detail.rs`).
  The XMA decoder state survives a save-over (`hle/modules/audio.rs:457`),
  proceeding ray queries are capped at 512 (`rayquery.rs:7771`), and a
  shader-visible table is committed only after its guard passes (SRT,
  `rayquery.rs`).
- **The tuning record.** [docs/env-options.md](docs/env-options.md) lists every
  `LVINUX_*` name in the tree, with its default where the source settles one,
  exact value semantics,
  read-once/liveness behaviour and reading site. The F1 menu exposes the curated
  subset.

### The 2026-12-10 – 2026-12-11 review-and-fix wave — implemented, not tested

A lane-by-lane review of the wave above: each finding was closed only after its
test was shown red under a deliberate perturbation and green after. Nothing in
this subsection has been run against the title either.

- **Eight ports, each behind a switch; seven off by default.** Mesh shaders tell the host their own
  vertex and primitive counts instead of the declared maxima, where the
  translator proves the shape from the IR, and an unproven shape keeps the
  maxima (`LVINUX_MESH_EXACT`, `meshexact.rs:1-43`, the LARP fork's
  `LARP_MESH_EXACT`). The culling chain can never be dropped by
  `LVINUX_SKIP_PIPELINES` and is waited for outside the frame's budget
  (`LVINUX_CULL_FIRST`, `pipeline.rs:788-800`; off because the markers are
  substrings of program names read from container bytes). A heavy submission is
  cut only at dependency-closed boundaries into two or three parts, each
  prepared and sent before the next is built (`LVINUX_SEND_PREPARED`,
  `queue.rs:176-211`; skuza-oss/vodka's `sendprep.rs` measures up to 1.29 ms a
  frame of CPU/GPU overlap and +4-7 FPS on the 1% low there). A title buffer
  that fell back to system memory may be given a device-local side under the
  same budget that refused it, at most 64 MiB a frame (`LVINUX_PLACE_MOVE`,
  `shadow/place_move.rs:74-81`). Title threads get the console's float mode —
  denormal results flushed, denormal inputs read as zero — unless
  `LVINUX_DENORMALS=keep` (`threads.rs:252-287`: a Windows thread starts with
  both bits off, and in the source reverb tails and fading voices then run 10
  to 100 times slower and crackle). The XMA decoder thread can take
  time-critical and Pro Audio MMCSS (`LVINUX_AUDIO_MMCSS`,
  `audio.rs:1092-1105`). The settings detour can floor shadow-soft-shadow and
  BVH quality at Low — a fidelity trade, kept opt-in (`LVINUX_RT_LOW_FLOORS`,
  `taa_bypass.rs:58-71,293-297`). And the driver's mapped shader-cache views
  can be trimmed out of the working set on an idle thread, five looks a minute
  apart, `\nvidia\dxcache\` by default (`LVINUX_DRIVER_CACHE_TRIM`,
  `drivercache.rs:1-11,135-163`).
- **Ray tracing.** A lifted `RayQuery`'s negative tmin is clamped to zero
  before the intrinsic (`rayquery.rs:67,7904-7923`; DXR defines a negative
  tmin as undefined). The full-content rehydrate path re-points its TLAS views
  at the serving buffer; a reuse key is installed at submission under an `Arc`
  identity check and only on its own buffer; a top-level BLAS left in place
  keeps naming its blases; and a failed plane upload returns its leased
  readback buffer to the pool instead of leaking it (`hwrt.rs`).
- **Memory and heaps.** A page mapped after a packed structure landed is
  adopted by it, an abandoned claim gives its pages back, and a copy the
  transport refuses gives its room bytes back (`memory.rs`
  `a_page_mapped_after_a_structure_landed_is_adopted_by_it`,
  `a_claim_given_up_gives_its_pages_back`; `heapfeed.rs`
  `a_refused_copy_gives_its_room_bytes_back`).
- **HDR and the picture (fidelity).** Paper white is now KWin's
  `sdrBrightness` for the output (`LVINUX_HDR_PAPER_WHITE`, 80 to 500, overrides
  it), else BT.2408's 203 nits, and the composer's scRGB mode-3 constant
  carries it instead of a fixed 203 on every display (`hdr.rs:231-235`,
  `compose.rs:685-689`). The F1 interface on a PQ present draws white at
  PQ(paper) rather than code 1023 (10,000 nits), and on an scRGB present at the
  paper white in 80-nit units rather than 1.0, which is only 80 nits
  (`font.rs:67-88`, `LVINUX_COMPOSE_SCRGB` on unless `0`); its glyphs decode
  with the composer's gamma 2.2 (`LVINUX_GLYPH_GAMMA22`). An unset root view
  always binds the null view — inside the bounded table path and outside it —
  never a previous recording's address (`draw.rs:3833-3852`); the menu hands
  old buffers to its fence-delayed release instead of leaking them
  (`host/menu.rs:969-977`); and a capture asked for one frame ahead is saved
  after its flight has finished, not at request time
  (`host.rs:18352-18639`, `capture.rs`).
- **Cache, formats and tooling.** The static-sampler list is published under a
  lock and renamed into place, so a reader sees the last complete list and a
  crash leaves it intact (`pipeline/samplers.rs:51-57,309-321`). BCPack gains
  SDK-free synthetic goldens for BC1 to BC7 (`bcpack_goldens/`, provenance in
  `docs/bcpack.md`). Offline `translate` runs the same `pixel_form` step as the
  runtime translator (`translate.rs:876-881`). The asset-policy dump detector
  was rebuilt across two fresh-eyes review rounds (bare and quoted sub-32-byte
  runs, label and prefix rules, adjusted maxima). And `docs/env-options.md` was
  re-anchored: every `LVINUX_*` name in the tree — its default where the source
  settles one — value semantics, liveness and reading site, checker-green.
- **Loader and play.** The loader sends a DLL's TLS callbacks before its
  `DllMain` on every process notice, as Wine does (`load_probe.rs:322-361`);
  the denormal mode is set where each title thread starts
  (`title_threads_flush_denormals_where_they_start`); `play` carries the
  switches it starts the title with through its environment sweep
  (`play.rs` `carried_switches`); and the loader's boundary test (a title
  address past the image) is in `load_probe.rs`.

The tuning record for every name above, with exact values, is
[docs/env-options.md](docs/env-options.md).

### The base since 2026-11-26: foxhound

On 2026-11-26 this fork moved onto
[readmet3xt-lab/foxhound](https://github.com/readmet3xt-lab/foxhound)
(`02fc18a`, GPL-3.0-or-later). On the same PC it ran the same rooms at close to
twice the frame rate of what this fork had, at a higher resolution, so its
tree is now this one's, with its history kept, and this fork's own additions
are on top. What foxhound is and how it got there is in its own README, kept as
[docs/README-foxhound.md](docs/README-foxhound.md); its measurements are in
[docs/findings.md](docs/findings.md).

What foxhound brings:

- the Series X profile at a native 2560x1440;
- DLSS Super Resolution and DLSS Frame Generation through NVIDIA Streamline,
  loaded when the game runs (nothing of NVIDIA's is needed to build);
- an estimate of indirect light and of reflections in place of the title's ray
  tracing, and fewer stalls at scene cuts.

What this fork has on top of it is under
[What this fork brings](#what-this-fork-brings) above.

## Where it stands

The numbers below are from earlier builds of this fork on a Windows 11 PC. The
current working tree (2026-12-11) targets Linux + an RTX 50-series card and is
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
  the current work targets. `LVINUX_BVH_BUILDER=1` runs the title's own builder
  instead (slow, and with a broken picture on this base); with ray tracing off,
  an estimate stands in for indirect light and reflections.
- **Frame generation needs room in the card's memory.** The layer fills the
  card with textures up to its budget; with frame generation on from the start
  the launcher holds a fifth of the budget back (a little less while it is only
  ready), so a few more textures can come late. Switched on from the menu on a
  full 12 GB card it can still say that memory is past the budget; it then
  runs, perhaps unevenly.
- **Frames are only generated while the game's window has the focus**, and
  about a second passes after a change before they come.
- **The first run of every new build stutters** while the driver compiles
  pipelines (foxhound's README, *Warming up*, says how to make them ahead).
- "SAVE AND RESTART NOW" can leave the old game's process behind without a
  window; it goes when the PC restarts.
- What foxhound lists as wrong (the heat-haze pass left out, hitches in
  cutscenes) applies here too.

## How to run it

You need Windows 10 or 11 (x64), a CPU with AVX2, 32 GB of RAM or more, an
SSD, an NVIDIA GeForce RTX card with a recent driver (RTX 40 or later for frame
generation, with hardware-accelerated GPU scheduling on; more than 2x needs an
RTX 50), [Rust](https://rustup.rs) (the toolchain is pinned), the Visual Studio
Build Tools with "Desktop development with C++", and **your own dump** of the
title's Xbox Series build v1.0.2.1 (the folder with
`game_scarlett_master.exe`).

The translated shaders need a D3D12 runtime and GPU driver that support Shader
Model 6.6 with directly indexed descriptor heaps. Parts of the world drawn with
mesh shaders also require GPU support (`D3D12_OPTIONS7`). GeForce RTX 20 series
and later have this feature. GeForce GTX 10 series cards lack it even with the
Agility SDK installed.

```powershell
git clone https://github.com/HyperRamzey/LVInux.git
cd LVInux
copy lvinux.example.toml lvinux.toml      # then set game_dir to your dump's folder, outside this one
.\Get-NVIDIA-DLSS.cmd                        # once: NVIDIA's DLSS and frame generation files, about 70 MB
.\Get-D3D12.cmd                              # once, Windows 10 only: Microsoft's newer Direct3D 12 runtime, about 22 MB
scripts\play-nvidia.ps1 -Exe 'D:\Games\MyDump\game_scarlett_master.exe'
```

The first start builds the layer (a few minutes). `Get-NVIDIA-DLSS.cmd` gets
NVIDIA's files from
[NVIDIA-RTX/Streamline](https://github.com/NVIDIA-RTX/Streamline) into
`nvidia-sdk\` (git-ignored). They are NVIDIA's, under NVIDIA's licences, which
are saved beside them; this repository does not carry them and may not. Nothing
is downloaded unless you run that file; `LVINUX_STREAMLINE_DIR` names another
folder if you have the Streamline SDK already.

`scripts\play-nvidia.ps1` is `scripts\play-foxhound.ps1` under the name this
fork has always had; its options:

| Option | What |
|---|---|
| *(none)* | Series X profile, 2560x1440, DLSS Quality, no frame rate cap, frame generation ready but off |
| `-FrameGen`, `-FrameGenX 4` | frame generation on from the start, 2 to 6 frames shown for each one rendered |
| `-Dlss off` / `dlaa` / `balanced` / `performance` | the title's own upscaling, or another DLSS mode |
| `-Fps 60` | a frame rate cap (30 is the title's own) |
| `-SeriesS` | the Series S profile: 1280x720 inside, faster, softer |
| `-Res 1080to1440` / `4k` | scene at 1080p upscaled by the title / the stock 3840x2160 output |
| `-FrameGenReady` | frame generation made ready but off, so the F1 menu can switch it while playing (costs frame rate: ready, frames go through Streamline's swap chain; without it, a change in F1 takes effect at the next start) |
| `-FgType auto` / `dlss` / `fsr` | which frame generation (see the top of this page); FSR 3's DLLs from `LVINUX_FIDELITYFX_DIR`, else `amd-sdk\FidelityFX\bin` here |
| `-Preload` | every shader and the pipelines of earlier runs made before the game starts (once per build or driver; what is done is kept), with a progress window over the title's own splash screen: the step, how far it is, about how long is left, and Skip (or Esc) to start the game at once |
| `-Splash <file or URL>` / `-NoPreloadWindow` | another picture behind the preload's window (a URL is fetched once into `%LOCALAPPDATA%\lvinux\splash`) / the preload's progress in the console only |
| `-Build diag` | the diagnostics build (slower; captures, timelines, recording time in the F3 panel) |
| `-More @{LVINUX_X='1'}`, `-More LVINUX_X=1` | add or override any switch (the second form where a hashtable cannot be written: Steam's launch options, `play-args.txt`) |

The script reads F1 settings from `lvinux-settings.txt` in `LVINUX_HOME`
when set, or in the repository folder by default. Rename that file to restore
the script defaults. To switch to full screen, start the game and run
`.\scripts\fullscreen.ps1` in another window. Alt+Enter toggles borderless
full screen; exclusive full screen isn't used. The launcher prints its
log path at startup. Run `lvinux.exe config` to see the active save directory.

`Play-MyRig.cmd` (`scripts\play-rig.ps1`) is a wrapper around `lvinux.exe play`
that checks the PC first (commit room, a game process left behind, fast and slow
cores, the card's memory) and picks the settings for it. Its `-Summary` turns a
run's log into frame rate, stalls and memory numbers, so settings can be compared.
See [docs/rig-launcher.md](docs/rig-launcher.md).

If the menu works but loading a scene closes the game, see the
[Windows memory troubleshooting guide](docs/windows-memory.md). It shows how
to check memory on systems with 32 GB of RAM or GPUs with 8 GB of VRAM.

## Tuning: every option in one place

The complete record is [docs/env-options.md](docs/env-options.md): every
`LVINUX_*` name in the tree, its default where the source settles one, the exact strings it accepts, whether
it is read once or can change mid-run, and the file:line that reads it.

- Most switches are read once per run into a `OnceLock`; in a diagnostics build
  `LVINUX_AB` can flip them between phases. `toggled!` names are on unless the
  value is exactly `0`; `asked_for!` names are on only when it is exactly `1`.
- The F1 menu writes the curated subset to `lvinux-settings.txt`; every other
  switch is for A/B runs, the launcher's `-More`, or the environment.
- Where to start: ray tracing `LVINUX_HW_RT`, `LVINUX_BVH_*`,
  `LVINUX_HW_RT_*`; frame generation `LVINUX_FRAMEGEN_X`,
  `LVINUX_DLSS_PRESET`, `LVINUX_DLSS_DYNAMIC_MFG(_RATE)`; HDR `LVINUX_HDR`;
  memory `LVINUX_AS_POOL`, `LVINUX_HEAP_FEED`, `LVINUX_TEXTURE_DETAIL`,
  `LVINUX_LARGE_TEXTURE_FIRST`; translation `LVINUX_TRANSLATOR`,
  `LVINUX_DXIL`, `LVINUX_TRANSLATE_JOBS`; diagnostics `LVINUX_CARD_TIME`,
  `LVINUX_DENOISE_CENSUS`, `LVINUX_FRAME_SAMPLES`, `LVINUX_MEMORY_TRACE`;
  presentation `LVINUX_PRESENT_*`, `LVINUX_TEARING`, `LVINUX_PRESENT_PACE`.
- A switch that changes emitted shaders or shader-cache contents must join the
  cache key; the catalog's "Shader-cache key coverage" section lists the audited
  ones.

## How it works, and the findings

- [docs/README-foxhound.md](docs/README-foxhound.md): foxhound's own README
  (set-up by hand, warming up, its switches).
- [docs/troubleshooting.md](docs/troubleshooting.md): common errors and what
  to do about them.
- [docs/architecture.md](docs/architecture.md): the layer's parts.
- [docs/findings.md](docs/findings.md): measurements behind the choices.
- [docs/dlss.md](docs/dlss.md): DLSS and Frame Generation.
- [docs/unified-memory-classes.md](docs/unified-memory-classes.md): copy-back
  by memory class (opt-in switches that skip copying back what the title does
  not read).
- [docs/linux-proton.md](docs/linux-proton.md): building on Linux and first
  runs under Proton (experimental).
- [docs/fork-ray-tracing.md](docs/fork-ray-tracing.md): the title's ray tracing
  and the light estimate.
- [docs/asset-policy.md](docs/asset-policy.md): what may and may not be in this
  repository.
- [docs/crash-addresses.md](docs/crash-addresses.md): the stops seen most often,
  by their address in `crashes.log`, with what is known of each.

## Tricks and sources

A record of the performance, memory and ray-tracing mechanisms in this tree that
came from another project: what each does, the commit and file it was taken
from, and where it stands here. The list was checked against the source — the
switch, the function, its tests — not against the research reports alone. A
mechanism that was read and measured elsewhere but is not in this tree is under
[Sourced, not taken](#sourced-not-taken), with the reason.

`wave tree` is the December 2026 work still uncommitted at `697ab0a1`; `HEAD`
is committed at or before that commit; `base` came with foxhound on
2026-11-26. In `From`, the commit is the source's; the file is the source's
where the report records it, and this tree's where the port kept only the
commit. Short names are the forks as the reports and the tree's own comments
name them. A row is performance or memory work unless tagged: **fidelity**
changes what is drawn, and **perf+fidelity** marks one that does both.

### Shader translator

| Trick | What it does | From (commit, file) | Here | Landed |
|---|---|---|---|---|
| `LVINUX_HOST_FLOAT` | Writes the RDNA float forms the host gives bit-exactly as one instruction (`MAX_MIN`, `LEGACY`, `MED3`, `ZERO_SIGN`; never `FRACT`) | foxhound `9b11fac5`, through HUAXIANs/VIctory-RTX `7ef45ba4` (`DARNER_HOST_FLOAT`), from KyleS98/VIctory-Neo `e23accf` and Corgansm/victory-corgi `f9cf4cb3`; `emit/mod.rs` | off; `=1` or a bitset | wave tree |
| `LVINUX_MASK_PHI_SAME` | Joins lane-mask phis that agree on every edge into one, so waterfall loops over per-lane descriptors prove uniform and lose group barriers (decal classification 148 to 36 barriers in the source) | [crbns/victory-tapin](https://github.com/crbns/victory-tapin), `structure.rs:545-557,871-885` | off; `=1` | wave tree |
| `LVINUX_EXCHANGE_JOIN` | First-lane reads over two host waves in one exchange: two group barriers, not four | tapin, companion of the above | off; `=1` | wave tree |
| `LVINUX_FAST_MATH` | **perf+fidelity.** `nsz`/`arcp` fast-math flags for general floating-point ALU (`0x18`); `3`/`fast` is full `0x1F`, opt-in only | [VGLALALA/ReVictory-RDNA3](https://github.com/VGLALALA/ReVictory-RDNA3) `VICTORY_FAST_MATH`, `emit/mod.rs:414-427` | off | wave tree |
| `LVINUX_F32_DENORM` | **perf+fidelity.** f32 denormal handling, `ftz` or `preserve` | ReVictory-RDNA3, `choices.rs:63,72` | off | wave tree |
| `LVINUX_CODE_TABLE_AFTER` | Starts each program's constant table where its code ends: on d9978, 18,368 to 632 bytes a thread (29.06x) and its container 91,352 to 64,744 bytes | CNF-Larp, `larp-shader/src/emit/lower.rs:2873-2878` | off; play profile on | HEAD |
| `LVINUX_LICM_CBUF` | Hoists loop-invariant constant-buffer rows out of conditional blocks (2 also hoists descriptor handles); 2.8 ms of an RTX 2080 Ti's frame in the source | Darner `de329bf`, `emit/bitcode/opt.rs` | 1 | HEAD |
| Legacy-multiply family: `LVINUX_LEGACY_MUL_FORMS`, `LVINUX_LEGACY_FINITE`, `LVINUX_MOVREL_WATERFALL`, `LVINUX_SHADER_LOOP_LIMIT_OF` | Bitcasts the source before `x*x`, assumes finiteness, takes the M0-loop proof, and limits the title's shadow-tile loop | Darner `de329bf`, which withdrew the finite default in `a3ac0c7a`; `emit/bitcode/opt.rs`, `emit/lower.rs` | forms off; finite 0; waterfall on; limit `7b2c3c1db2298f44:1024` | HEAD |
| `LVINUX_JOIN_EDGES` | Leaves a block with no phi and no instruction, only a branch, out of the translated structure and rewires its successors' phi inputs, so a loop whose exits all lead to one join has one exit block; exact, no instruction moves; two of larp's compute programs went 144 to 72 and 96 to 45 VGPRs (RX 7900 XT) | CNF-Larp `ca64b8f` (`LARP_JOIN_EDGES`; read-only clone at `bb5ca5b`), ours `emit/bitcode.rs` (`skip_empty_edges`) | off; `=1` | wave tree |
| `LVINUX_LOOP_EXIT` | A counted loop meets its iteration limit in the branch and leaves through the loop's own exit, instead of returning from the program at the latch, which kept the whole program's values live through its loops; `CS_Gather_Classified_19` went from 256 VGPRs plus spills to 144 (RX 7900 XT) | CNF-Larp `ca64b8f` (`LARP_LOOP_EXIT`; read-only clone at `bb5ca5b`), ours `emit/lower.rs` | off; `=1` | wave tree |
| `LVINUX_PAIRED_FOR` | Falls back to the paired form for named programs (Leila translates 23 more refused programs) | Leila V2 `0008` `Lc3b6cc81`, `lower/analysis.rs` | off (work in progress) | HEAD |
| `LVINUX_NAN_SCRUB`, `LVINUX_NAN_SCRUB_BITS`, `LVINUX_NAN_SCRUB_INF` | **fidelity.** Catches a NaN at the packed-word store before blur and the upscaler spread it | rorodev6's lvinux-nvidia-megafork; bits from ProjectLeonida/mandy `60507626e`, inf from `9c31718bc`; `emit/lower.rs` | scrub off, play sets it; bits and inf off | HEAD |
| `LVINUX_SHADER_OPT` WIDE (bit 64) | Reads four dwords a call instead of one | fxceless/victory-fork `c36971b2`, `emit/bitcode/opt.rs` | on in the default pass set | HEAD |
| Unfolded tiled and hair-shadow programs | Leaves `CS_ShadowRenderTiled*` and `CS_GenerateShadowMasks_HairOnly` unfolded (picture unchanged, -1.3 ms of an RTX 2080 Ti's frame) | Darner `de329bf`, `emit/mod.rs:1908` | on for those programs; `LVINUX_WAVE_FOLDED_SKIP=` disables the list | HEAD |

### Host and submission

| Trick | What it does | From (commit, file) | Here | Landed |
|---|---|---|---|---|
| `LVINUX_SLOT_EVICT` | The eviction look on a `lvinux-slot-look` thread over 4096-entry table parts; in the source it takes 57-104 ms of every sweep off the submitting thread | upstream `origin/main` `5a1c053f`, `8c82f6e4`, `846517fd`, `1de7f34f`, `a0f5fc32`, `7a216250`; `resource/slot_look.rs` | off; `=1` | HEAD |
| `LVINUX_PLACED_SEEN`, `LVINUX_VIEWS_SHARDED` | A 1024-slot per-thread placed-texture cache and a 17-lock `ReadMostly` around `VIEWS` (-16 ms a frame at 8 list threads in the source) | MiniVI `5bfc066`, `listcpu.rs` | on; `=0` restores | HEAD |
| `LVINUX_HEAP_SYNC_AT_SUBMIT` | Asks a heap-sync round at submit, so it runs while the submission waits in the line | Belobug/VIctory-Belobug-AMD `673be0e` and `a609a2f`, `heap_marks.rs` | off; `=1` | HEAD |
| `LVINUX_SYNC_IN_PLACE`, `LVINUX_SYNC_FINE` | Reads a changed heap page in place, 32 bytes at a time; gives a thread 2 pages and 64 records | Belobug `15ab94e` and `a284ca7`, `descriptor.rs` | off; `=1` | HEAD |
| `LVINUX_PRELUDE_UPLOADS` | Records sampled-texture uploads in the submission's prelude | Belobug `5d6bd84`, `texture.rs` | off; `=1` | HEAD |
| Descriptor WC metadata shadows | Skips the write-combining store when the stride or address is unchanged | MiniVI `25d7565`, from ReVIctory `1ee967b`; `descriptor/host.rs` | unconditional | HEAD |
| Batch slot release | One batch release per heap and id instead of one per range | LowStutter `8ab52551`, `draw.rs:8347` | on | HEAD |
| `LVINUX_DSTORAGE_PRIORITY` | A quarter of DirectStorage workers at normal priority when they would share the frame's processors | LowStutter `e65df0a4`, `lvinux-hle/src/modules/dstorage.rs` | on; `=0` off | HEAD |
| `LVINUX_TEXTURE_HASH_EVERY` | Hashes a guarded no-write texture every 64th frame; new textures start cold (texture pass 6.0 to 2.5 ms in the source) | LowStutter `6ea9c0f8` and `53c19749`, `texture.rs` | 64 | HEAD |
| `LVINUX_PROCMEM_WALK` | The process-memory walk, which held the address-space lock for 0.3-1.1 s every 5 s | LowStutter `0e031c1e`, `procmem.rs` | off; `=1` | HEAD |
| `LVINUX_PRESENT_PACE` | Holds an early present on its own thread to the frames' mean interval | Darner `02c89696`, `host/pace.rs` | on; `=0` off | HEAD |
| `LVINUX_SWEEP_OFF_THREAD` | The sweep on a thread of its own | Darner (`SWEEP_OFF_THREAD`), `host/sweeper.rs` | off; `=1` | HEAD |
| `LVINUX_ASYNC_SUBMIT` | The line's thread sends submissions instead of the caller | fxceless/victory-fork `f85101b6`, `queue/behind.rs` | off; `=1` | HEAD |
| `LVINUX_PARTS_ONE_CALL` | A flight's joined parts go in one `ExecuteCommandLists`, with a global barrier between parts | VIctory-xmem `294219a` (`host.rs:3148-3170`) and `8c4e663` | off | wave tree |
| Padded made-lock stripes | Keeps independent hot descriptor lock stripes on different cache lines (small heaps stay compact) | xmem `8c4e663` and `ea686d2`, after ReTerryDavis/ReVIctory `edc321a`; `descriptor/host.rs` | unconditional | wave tree |
| `texture_at` outside the table lock | Makes the placed texture after dropping `PLACED_TEXTURES`; `MAKING` stops twins (in the source about 40% of list calls of 5 ms or more waited on that lock) | xmem `f84b643` (`resource.rs:3978`); ours `resource.rs:5928` | unconditional | wave tree |
| `LVINUX_REMAP_SYNC` | Runs what the queue holds before each page-mapping copy | Steenax6/LVInux-NVID `9e7edae`, `df2c40c`, `b63c115`, `queue.rs` | off; `=1` | HEAD |
| Land before remap | Lands flights before the title maps pages | Steenax6/LVInux-NVID `20315a5`, `host.rs` | on; `=0` off | HEAD |
| `LVINUX_SUBMIT_SPLIT`, `LVINUX_OFF_LINE` | The sender publishes a submission's slots, off the line's thread | Biskwit/LVInux-reloaded `d5bd9d8` and `821867c`, `host.rs` | off; `=1` | HEAD |
| `LVINUX_JOIN_PARTS`, `LVINUX_JOIN_LISTS` | Joins parts of submissions (and lists) into one pass | fxceless/victory-fork `39731795`, `host.rs` | off (1 part, 48 lists) | HEAD |
| `LVINUX_GUARD_HOT` | Keeps a hot write-watched block open for 20 ms, under Wine only (frames over 70 ms 331 to 286 in the source) | CNF-Larp `watch.rs:475`; Darner `reference/larp/docs/environment-variables.md:76`; MiniVI v2.0 `watch.rs:474-499` | 20 ms under Wine, off elsewhere | wave tree |
| Texture-ahead late-completion guard | Ignores a `finish` that completes after its request was dropped | Darner `ahead.rs:515-532`, `texture/ahead.rs` | unconditional | wave tree |

### Memory and VRAM

| Trick | What it does | From (commit, file) | Here | Landed |
|---|---|---|---|---|
| `LVINUX_RECLAIM_BACKOFF` | After a reclaim yields under 128 MiB, holds low-free data non-elevated for 10 s instead of trimming every 250 ms (10.5 to 24.4 fps in the source) | eikkapine `ecd57c1`, `residency.rs` | on; `=0` off | wave tree |
| `LVINUX_FORCE_PRESSURE` | Reports host memory pressure from the first frame — prefetch held back, idle upload storage given back — instead of waiting for a measured sample to cross the line (Arbor's 16 GB RTX 5070 Ti doubles its frame time when free RAM sits just above 3 GiB; foreign evidence, not measured here) | Arbor `fddcfab`, `residency.rs:285-296` | off; `=1` | wave tree |
| `Memory::land` page probe | Asks the working set before the page table when landing (8 to 0.45 ms in the source) | xmem `76eddb8`, `memory.rs` | unconditional | wave tree |
| `LVINUX_PAGE_ASK` | One-page protection from `K32QueryWorkingSetEx`; falls back to the region walk (91 asks of 245 us, 22 ms a frame in the source) | NVIctory `watch.rs:3860-3900`, `watch.rs` | on; `=0` walks | wave tree |
| `LVINUX_GPU_COPYBACK` | Leaves GPU-written copy pieces on the card, with `PAGE_NOACCESS` tripwires for the first host touch | [Xbygone/victory-bygone](https://gitlab.com/Xbygone/victory-bygone), `victory-gpu/src/shadow.rs`; `shadow/gpu_only.rs` | off (mode 2 recommended) | wave tree |
| AVX2 `merge_piece` | Vector merge of the bytes a copy's card side changed (673.6 to 98.7 ms, scalar to AVX2, 6.83x) | eikkapine, `shadow.rs` | detected at run time | wave tree |
| AES-NI texture digest | Eight AES rounds over 128 bytes at a time to tell a texture changed | Leila V2 `82424d1`, `engine/patches/0003.patch:198-239`, `texture.rs` | used where AES-NI | wave tree |
| `LVINUX_HEAP_WORKER` | The texture upload pass on a thread of its own (6.2-6.7 to 8.65-9.53 fps in the source) | ProjectLeonida/mandy and xbygone, `host/heap_worker.rs` | off; `=1`; inert until `LATE_WAIT` hooks it | wave tree |
| `LVINUX_TEXTURE_DETAIL` | **perf+fidelity.** Starts host copies of streamed textures one or two mip levels below the level the view chose, cutting the bytes a copy reads and the VRAM it holds (never targets, volumes, MSAA, slice arrays or one-level chains) | CNF-Larp (`texture_detail`; no commit recorded), `cardmem.rs` | off; `1` or `2`, F1's TEXTURE DETAIL | HEAD |
| `LVINUX_PLANE_SAME`, `LVINUX_ROOM_REAL` | Drops a repeated plane fill; counts only real room | foxhound `4349ab56`, `texture.rs`, `resource.rs` | on; `=0` off | base |
| `LVINUX_GPU_RO_SKIP` | Leaves out of copyback the ranges a draw declared read-only | foxhound, `shadow.rs` | on; `=0` off | base |
| `LVINUX_SOFT_VIEWS`, `LVINUX_LAZY_VIEWS` | Views told as mapped without a protection change; the view table filled lazily | xmem, `lvinux-hle/src/modules/xmem.rs` | soft views on, `=0` off; lazy views off, `=1` | HEAD |
| Pool in 64 KiB multiples | Host pool places resources in 64 KiB multiples | Belobug `c278f0d`, `pool.rs` | on | HEAD |
| `LVINUX_POOL_TIGHT` | Places textures at the host's own tight alignment (`D3D12_RESOURCE_FLAG_USE_TIGHT_ALIGNMENT`, feature tier 1 or more) instead of a whole 64 KiB multiple: in the source 1,161 to 108 MB of rounding, 415 MB more texture on the card and 68.4% fewer evictions (RX 7900 XT under RADV); off here until a run of ours, because tight placement is named in the GPUVM-fault reports | VIctory upstream `51704b2` (`pool.rs:953-958`); xmem carries the `=0` hatch and records the measurement at `b2676d6` | off; `=1` | wave tree |
| External texture preparation | Prepares a title texture's host copy for a host library's compute use | DexNom/VIctory, `crates/lvinux-gpu/src/external.rs` | on | HEAD |

### Ray tracing

| Trick | What it does | From (commit, file) | Here | Landed |
|---|---|---|---|---|
| `LVINUX_HW_RT` | **fidelity.** Lifts the title's ray tracing to host DXR 1.1 structures, bypassing its builder (about 180 ms of GPU time in the measured 1440p frame) | Leslie-d-a/VIctory-NVIDIA-HWRT `61e389e0` and `5f55bca8`; dakisback2/LVInux-Nvidia-Linux `ecc49d5b` and `72f8316a`; mrvdkpro/LVInux-NativeRT ideas; akimfomin issue #8; `hwrt.rs` | opt-in | HEAD |
| `LVINUX_HW_RT_SOFT_READS` | Copies the title memory a BLAS build reads (transforms, quant24 vertices, meshlet and plain indices) out through `read_into`, as the GPU side reads it, instead of materialising soft views in place: 1,584-4,490 mappings every 10 s while the world streams with RT on; Darner measured RT driving at 12.5-17.5 fps before and 20-35 after (RTX 5090) | longroad `231c2dd` (`LONGROAD_HW_RT_SOFT_READS`; `hwrt.rs:373-384`) and Darner (`DARNER_HW_RT_SOFT_READS`; `hwrt.rs:529-538`) | off; `=1` | wave tree |
| `LVINUX_HW_RT_TLAS_FRESH` | Gives every TLAS build a buffer of its own instead of rebuilding the last one in place, so a copy that named the old buffer is never rebuilt under its readers; Darner ran about 1.5 h of hardware RT without the device hang it otherwise met | Darner, upstream #567, `hwrt.rs` (`tlas_fresh`) | off; `=1` | wave tree |
| `LVINUX_HW_RT_REFIT_BUILT` | A refit reads only a source whose build has been submitted; one whose build was in a later or never-submitted list is built anew, instead of reading zeros or a previous tree from reused heap (dozens a minute on an RX 7900 XTX) | Darner, `hwrt.rs` (`refit_sources_built`) | off; `=1` | wave tree |
| Ray-query translation | **fidelity.** Lowers the title's inline ray queries to DXIL | Leslie-d-a `570a7f7c`; dakisback2 `85b0b11b`; `emit/rayquery.rs` | on with HW RT | HEAD |
| Xbox BVH calls | **fidelity.** Binds the title's BVH calls to host structures | Leslie-d-a `61e389e0`; dakisback2 `ecc49d5b`; `lvinux-hle/src/modules/xboxbvh.rs` | on with HW RT | HEAD |
| `LVINUX_RT_PRESET` | **perf+fidelity.** ReVIctory's GI preset patch: probe layers, ray counts, resolution shifts and far distances, checked by scalar signature before anything is written | ReTerryDavis/ReVIctory `925ac0a`, `lvinux-loader/src/rt_preset.rs` | off; `balanced` or `performance` | HEAD |
| `LVINUX_BVH_SIZE_ANSWER` | **perf+fidelity.** Answers the builder's size query after it ran, not with the sizes from before (broken structures and a frame-time climb otherwise) | eikkapine (`VICTORY_BVH_SIZE_COPY`), `dxr.rs` | on with the builder; `=0` off | HEAD |
| `LVINUX_AMBIENT` | **fidelity.** Puts an estimate of the scene's light in the probe-resolve image where traced light found nothing (a share of it; `constant:<level>` for Belobug's form) | placement from Belobug `06031237`, `4f45ab88`, `cd9f78ce`; estimate from avatarmanz/VIctory-7900XTX `77137b9`, `126acb3`; `ambient.rs` | off; a share, or `constant:<level>`; `LVINUX_AMBIENT_RT` keeps it with rays | HEAD |

The `LVINUX_BVH_SIZE_COPY` copy itself stays off. The fork's apparent
default-on is gated on its builder (`VICTORY_BVH_BUILDER=1`); with the answer
on (`LVINUX_BVH_SIZE_ANSWER`, the default with our builder) the compacted
sizes are written to the title slot before submission, so the copy is
unnecessary outside the diagnostic `LVINUX_BVH_BUILDER=1
LVINUX_BVH_SIZE_ANSWER=0`.

### Fidelity

Ray-tracing and GI fidelity is in the table above; this table is the rest of
the picture — upscaling, frame generation, mips, interpolation, HDR and
post-processing.

| Trick | What it does | From (commit, file) | Here | Landed |
|---|---|---|---|---|
| DLSS Super Resolution | **perf+fidelity.** Replaces the title's FidelityFX upscale with DLSS from the same colour, depth, motion vectors, exposure and reactive mask; `LVINUX_DLSS_MODE` (dlaa, quality, balanced, performance, ultraperformance) and `LVINUX_DLSS_PRESET` (default, j, k, l, m) pick the scale and model | foxhound `02fc18a` (base), `streamline.rs` | off; launcher sets `LVINUX_DLSS=1` (`-Dlss off` leaves the title's upscaler); the mode and preset switches are this fork's | base |
| DLSS Frame Generation | **perf+fidelity.** 2x on the base, extended here to 2, 4 and 6 frames shown for each one rendered | foxhound `02fc18a` (base), `streamline.rs` | off; `-FrameGen` or `LVINUX_FRAMEGEN=1` | base |
| FSR 3 camera inputs | **fidelity.** Takes the camera pose from the title's fullscreen velocity pass and associates it with an FSR upscale in submission order | Marvisak/VIctory PR #2751, `streamline/fsr/camera.rs` | on with FSR frame generation | HEAD |
| FidelityFX resource states | **fidelity.** Maps the title's FidelityFX state flags to the host states the upscaler and DLSS inputs need | DexNom's `fidelityfx.rs`, `streamline/plan.rs:228` | on | HEAD |
| Cube mip by footprint | **fidelity.** Cube samples with gradients select their mip by footprint, as the console does | DexNom/VIctory `921d8d3b`, `emit` (`cube_lod_tests.rs`) | on | HEAD |
| Mesh output interpolation | **fidelity.** Gives mesh-shader outputs the interpolation modes their PSV0 signature declares, as vertex outputs already had | DexNom/VIctory `5f4c3df4`, `emit/mod.rs:2285` | on | HEAD |
| Empty BVH slots | **fidelity.** An empty slot's inverted infinite bounds never come before the children a ray enters | DexNom/VIctory `bc3cd4b0`, `bvh.rs` | on | HEAD |
| `LVINUX_BVH_NO_HIT` | **fidelity.** With the builder off, every node test answers no hit, so rays leave without walking unrehydrated memory (they count as unshadowed) | fxceless/victory-fork, `emit/intersect.rs:106` | off; `=1`, never with `LVINUX_BVH_BUILDER=1` | HEAD |
| Native 1440p frontend viewport | **fidelity.** Draws the frontend's last triangle with the 3840x2160 canvas viewport on a 2560x1440 target, so its projection lands at 1440p | DexNom's fork (`State::native_frontend_viewport`), `draw.rs:6682` | on with `LVINUX_NATIVE_1440P=1`, which the runner sets for the 1440p profile | HEAD |
| `LVINUX_HDR_CLAMP` | **fidelity.** Holds a pixel's float colour output to the console's HDR range, -65024 to 65024 | aki-gta6/aki-runtime `01f6f31` via ProjectLeonida/mandy `1411b6c`, `emit/lower.rs:306` | on; `=0` off | HEAD |
| `LVINUX_HDR` | **fidelity.** HDR10 presentation (PQ / BT.2020) when the output is in HDR: the title's HDR query answers the display's luminance, the HDR10 plane pairs with the swap chain's colour space, and the SDR interface is composed at the display's paper white. On Wayland the display's calibration is read from KWin's `kwinoutputconfig.json` (`sdrBrightness`, `maxPeakBrightnessOverride`), because upstream Wine reports SDR to Win32 there; DXGI fills what KDE does not name | Darner's `host/hdr.rs`; the KDE/Wayland merge this fork's; `host/hdr.rs`, `compose.rs`, `queue.rs` | off; `=1`; nits overrides `LVINUX_HDR_{MIN,MAX,FULL}_NITS`, `LVINUX_HDR_PAPER_WHITE`, output/file `LVINUX_HDR_OUTPUT`, `LVINUX_HDR_KDE_CONFIG` | wave tree |
| NaN/Inf-safe saturate | **fidelity.** A bit-level saturate that gives 1.0 for NaN or infinity instead of black, in the composer (black specks, black sun) | aki-gta6/aki-runtime `33c21b9` via ProjectLeonida/mandy `a8d2f48`, `compose.rs:90` | on; `LVINUX_COMPOSE_NAN=0` off | HEAD |
| Water height and flow maps | **fidelity.** Copies the ocean's two 256x256 maps and the 64x64 inland flow map back to title memory for the CPU, so boats float and steer | Darner `texback.rs` and ReVictory-RDNA3 `texback.rs:37`, `texback.rs` | on; `LVINUX_TEXTURE_BACK=0` none | HEAD |

Some categories have no pulled control of their own. There is no separate
sharpening switch: sharpening is whatever DLSS or the title's FidelityFX does.
Anti-aliasing is DLSS's DLAA mode or the title's FidelityFX, not a setting
added here. Anisotropic filtering is the title's sampler state, translated
rather than replaced. The denoiser remains the title's; the RT preset changes
what it is fed. Pulled shadow work is the unfolded tiled and hair-shadow
programs in the shader table, and ReVIctory's shadow, volumetric and raymarch
quality knobs, which are not taken (below). MFG Unlocker, which raises DLSS
frame generation above 2x, is a third-party mod loaded at run time, not a fork
pull.

### Sourced, not taken

Read and measured in another fork, left out here, with the reason:

- **O(1) descriptor and SRV caches** (eikkapine): our 256-entry cache is a
  linearly scanned `Vec`; the source's `heap_buffers` went from 136.8 to
  30.4 ms. Medium; split the caches into separate A/B runs first.
- **OS value waits** (`WaitOnAddress`, xbygone): the source replaces our
  `mwaitx`-to-`pause` patch with an OS wait; not ported.
- **Small placed-UAV pool** (NVIctory `f5e0eba`): our `uav_pool.rs` already
  prices create and fence at 0.30-1.60 ms a resource.
- **Tightest-fit placement** (longroad `44e7d6a`, a port of foxhound
  `b90bb90c`): ours is first-fit and counts resting pieces as room. Structural;
  measure over-budget seconds before and after.
- **`BIG_NO_BACK_MB`** (longroad `ea580ea`): ours disables the no-back path
  whenever hardware RT is asked for, so RT has no such path. The correctness
  trade is unmeasured here.
- **Descriptor-slot pressure trio** (Leila V2 `0002`): our ring is 393,216
  slots against their 262,144, so the pressure counters must be measured before
  porting. **Title-owns-the-copy** (Leila `0010` `Lf5c01e06`) is likewise not
  ported.
- **Per-list root and IA state cache** (MiniVI `0c7679d`; claimed only) and
  **interp-live pass** (MiniVI `32f3e00`; unmeasured): `LVINUX_STATE_CACHE` and
  `LVINUX_OPT_INTERP_LIVE` are not in this tree.
- **Per-site `s_barrier` narrowing** (vesper): soundness-sensitive, and the
  source records no frame-rate number.
- **Close-time refresh compaction** (vesper `faf3d56`): pure host work, low
  risk, still a rescan here.
- **Texture park** (LowStutter `3f5e236e`, `LVINUX_TEX_PARK`): needs residency
  accounting; the switch is not in this tree.
- **Title quality settings** (ReVictory-RDNA3, `title_quality.rs`, shadow,
  volumetric and raymarch knobs): 26.9 against 24.4 median fps in the source,
  with a real visual cost; not taken here.
- **`NONCOHERENT_NO_BACK`** (ReVictory-RDNA3): the A/B under hardware RT has
  not been run. **GPU-written eviction guard** (`a131f17`) is a correctness fix
  still to port.
- **`LVINUX_WAIT_RESIDENT=0` under Wine** (Slaktarn PR #40, unmerged): the
  switch itself is in this tree (`host.rs:263`: on unless `0`, and `textures`
  narrows the waits to texture blocks); not taken is the PR's `=0` arm as a
  Wine default — this tree's Windows device-loss history (the wait exists
  because of the n08/n11 losses) argues for an A/B under Proton first, with
  zero wait lines and no device loss in every OFF run.
- **Wineserver view-tree patch** (CachyOS/Wine `3217449b1f`): not shipped by
  default; the Proton build here predates the patch base, so a rebase is
  against CachyOS source.
- **Shader replacement** (larp `shader_replace.rs`, at `bb5ca5b`; the newer
  CNF tree at `459db13`): a `<hash>.<stage>.dxil` file beside the exe replacing
  one translated program's code is sound and portable — the translation still
  supplies the root signature and table plan — but the 85 shipped bodies
  encode larp's interface, not ours: a table-descriptor list at `t252` where
  our `SLOT_TABLE_STRIDES = 252` is a stride table, `0x104` as the group base
  where ours is `USER_ROOT_ADDRESS`, and structures at `t248..t251` where ours
  are `t230..t241`. Four container hashes match; none of the bodies is
  drop-in. Verdict LATER (`shader-replace-2.md`); authoring a d9978
  replacement is not for now, and the pack is policy-forbidden besides.

The gather-order and quartet reorder (`LVINUX_QUARTET_REORDER`,
`LVINUX_GATHER_ORDER`) are this fork's own analysis of d9978, not a pull.
`LVINUX_CARD_TIME` is this fork's own instrumentation; no external source for
it is recorded.

## Credits

A tree of other people's work with a little on top; the history is kept.

- **[foxhound](https://github.com/readmet3xt-lab/foxhound)** by
  readmet3xt-lab: the base of this fork since 2026-11-26, and through it:
- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors: the loader, the runtime services, the Direct3D 12 back end and
  the shader recompiler.
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)**,
  **[avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX)**,
  **[codec-d/cool_fox](https://github.com/codec-d/cool_fox)**,
  **[DexNom/VIctory](https://github.com/DexNom/VIctory)**,
  **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**
  and the others foxhound's README names.
- Everyone who sent pull requests to this fork before the move; that work is
  in the history, on the branch that was `main` until then.
- Testing save sharing (F1 > EXPORT SAVE / IMPORT SAVE) with their own saves, in
  [discussion #520](https://github.com/trustno1-coder/VIctory-NVIDIA/discussions/520):
  [DueTonight](https://github.com/DueTonight) and
  [mikan123pro](https://github.com/mikan123pro).
- NVIDIA Streamline, DLSS and Reflex are NVIDIA's; they are loaded at run time
  from a folder you supply.
- Much of this fork's code was written with
  [Claude Code](https://claude.com/claude-code).

## License

GPL-3.0-or-later, as LVInux and foxhound. See [LICENSE](LICENSE); the one file
that is not covered is named in [docs/asset-policy.md](docs/asset-policy.md).
