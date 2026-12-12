# History, features, and the December 2026 waves

The [README](../README.md) gives the overview. This file keeps the fork's full
provenance and the record of what its waves added, moved out of the README on
2026-12-11 unchanged except for the links.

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
[docs/optimizations.md](optimizations.md); the run matrix is its section 10.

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
- **The tuning record.** [docs/env-options.md](env-options.md) lists every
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
[docs/env-options.md](env-options.md).

### The 2026-12-11 wave — new mechanisms, implemented, not tested

The wave after the review-and-fix pass, again static: nothing in this
subsection has been run against the title.

- **Ray tracing, from VIctory-xmem.** An updatable bottom-level structure the
  title stops using is rebuilt without its update reservation, on the proof
  that the reuse key of the last submitted build still describes every input
  range (the fork measured 1,695 MB to 455 MB on an RX 9070 XT;
  `LVINUX_AS_DEMOTE`, on; 300 frames of idleness, `LVINUX_AS_DEMOTE_FRAMES`).
  Spare build memory nobody takes is let go after ten seconds
  (`LVINUX_AS_IDLE_SECS`), and adjacent structure size queries of one type go
  in a single call, up to 32 (`LVINUX_AS_SIZE_BATCH`, on). The translator can
  skip procedural primitives in a lifted ray query
  (`LVINUX_RAY_SKIP_PROCEDURAL`, in the shader-cache key).
- **Memory, from MiniXS.** A four-stage governor steps a texture-dimension cap
  and the texture-detail drop as the host's DXGI budget and use near their
  line, with the fork's hysteresis (2 s over budget, 5 s over target, 15 s
  under; `LVINUX_CARD_GOVERNOR`, off). A streamed copy can begin below its
  first level so both sides fit under a texel ceiling
  (`LVINUX_MAX_TEX_DIM`, off). The driver's mapped shader-cache views are
  trimmed out of the working set, on a pressure line that wakes the worker
  (`LVINUX_DRIVER_CACHE_PRESSURE_MB`, 3072 MB, beside the existing trim).
- **Submission and loading.** The title's compute lists can be split onto a
  second queue of the card (`LVINUX_ASYNC_QUEUE`, off; a plan-only mode and a
  real compute-queue mode, with the fork's one-fence rule). One host pipeline
  build serves every creation of the same pipeline (`LVINUX_COMPILE_DEDUP`,
  on; the source fork counts 441 duplicate starts over a 22,882-pipeline
  world load, 4 after). Quad-mask variants can be made during the load
  (`LVINUX_QUAD_PREWARM`, off; larp #970), and the load's pipelines kept for
  the run (`LVINUX_KEEP_WORLD_PSOS`, off; larp #967). A recorded run's file
  reads can be warmed into Windows' standby list
  (`LVINUX_DSTORAGE_PREFETCH_MB`, off; 6144 MB fits a 32 GB machine), and the
  title's Opus audio decodes on a worker pool of ours (`LVINUX_APU_POOL`, on;
  four threads by default).
- **The picture.** A sampler LOD offset with the DLSS programming guide's
  auto value (`LVINUX_MIP_BIAS`, off); DLSS Ray Reconstruction in place of
  Super Resolution where the title's own G-buffer guides exist
  (`LVINUX_RR`, off); the first-person view (`LVINUX_FIRST_PERSON`, off);
  and the two effects patches from ZiZc3's VI-Patch as Darner ports them
  (`LVINUX_NO_AIM_VIGNETTE`, `LVINUX_NO_LENS_FLARE`, both off). The
  settings detour writes the title's own ray-tracing quality fields
  (`LVINUX_RAY_TRACING`, off/reduced/full) and can floor the sun shadows
  (`LVINUX_RT_SHADOWS`). sov87's weather fixes are ported and pinned but not
  placed: this loader lacks the trampoline the fixes need
  (`LVINUX_WEATHER_FIX`, site check only).
- **Tooling.** `lvinux.exe nv-profile` writes the driver's own shader-heap
  profile (the 512 MB default can be exhausted by a ray-traced session,
  `0x887A0005`), and the F1 overlay gained a row for every switch above with
  its own three-line explanation.
- **Review.** Every lane above went through a fresh-eyes review with a
  named red under a deliberate perturbation; the findings and their fixes
  are in the wave ledger, and [docs/tricks-and-sources.md](tricks-and-sources.md)
  names each source commit and file.

The tuning record for every name above, with exact values, is
[docs/env-options.md](env-options.md).

### The base since 2026-11-26: foxhound

On 2026-11-26 this fork moved onto
[readmet3xt-lab/foxhound](https://github.com/readmet3xt-lab/foxhound)
(`02fc18a`, GPL-3.0-or-later). On the same PC it ran the same rooms at close to
twice the frame rate of what this fork had, at a higher resolution, so its
tree is now this one's, with its history kept, and this fork's own additions
are on top. What foxhound is and how it got there is in its own README, kept as
[docs/README-foxhound.md](README-foxhound.md); its measurements are in
[docs/findings.md](findings.md).

What foxhound brings:

- the Series X profile at a native 2560x1440;
- DLSS Super Resolution and DLSS Frame Generation through NVIDIA Streamline,
  loaded when the game runs (nothing of NVIDIA's is needed to build);
- an estimate of indirect light and of reflections in place of the title's ray
  tracing, and fewer stalls at scene cuts.

What this fork has on top of it is under
[What this fork brings](#what-this-fork-brings) above.
