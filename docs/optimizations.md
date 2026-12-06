# The optimisation catalogue — every lever we know of, with evidence

Status: **living document, first assembled 2026-12-04.** This is the magnum opus
of performance work for VIctory-NVIDIA: what the frame costs, what has been
tried, what the other PortWatch builds do, what the literature offers, and what
to measure next. The working plan stays in `docs/roadmap.md`; this file is the
synthesised catalogue and the place a new contributor should start.

Target: **stable 30+ fps with RT on at native 1440p** (frame generation does not
count toward the number). Platform: RTX 5070 (GB205, 48 SM, 4th-gen RT,
5th-gen tensor, SM 6.9), Linux + Proton/vkd3d-proton, the title's GFX10 shaders
translated to DXIL. Up to **32 agents** may run concurrently on this work
(operator-raised cap, 2026-12-04; subagents may spawn their own within the same
total). Toolchain: `nightly` via `rust-toolchain.toml`, edition `future`
(`cargo-features = ["unstable-editions"]`) with rustfmt `style_edition = "2027"`.
Declared `rust-version` is 1.95 (raised from 1.89 on 2026-12-04: the
`fetch_update`→`try_update` migration uses stdlib items stable since 1.95;
nightly-only build, so the floor is the newest stdlib API in use).

## Evidence grades

Every claim below carries one of these; never promote a claim between grades
without a measurement.

- **[M]** measured in our own run logs on this machine (log name + frame line).
- **[F]** measured by another PortWatch build and reported by it (link).
- **[C]** claimed (README/commit message) with no measurement shown.
- **[T]** theory or literature, not yet tried here.

Every measurement made before 2026-12-04 was taken on the previous NVIDIA
driver; the baseline is now **620.85.02** and must be re-measured before deltas
from it are trusted.

## 1. What the frame is made of (our measurements)

- [M] Native 2560x1440, RT on, no frame generation: light shot 205.7 ms; heavier
  shots 206.0–206.9 ms; heaviest 594.4 ms. The card is the wall (title-list card
  time 97–100% busy). Frame/card-list ratio 1.16–1.17, so the layer's own
  overhead is ~15–17%.
- [M] The heavy frame is dominated by one dispatch: `d9978c76c746d809`
  (CS_ReconstructRaymarchClassifiedFull) — 445.17 ms of 594.4 ms (75%), 459.5 ms
  per dispatch. It is a float, texture/bandwidth-bound screen-space
  reconstruction (40 `image_gather4_lz`, 31 `image_sample_lz`, 16
  `image_load`, no RayQuery/BVH instructions), stall-bound on dependent texture
  loads. Its DXIL is 2.76x the native instruction count with ~29% exact-RDNA
  float emulation (R1a).
- [M] Light window: card idle 1.3–32.5 ms behind the submitting thread in 76–99%
  of samples — CPU-bound stretches alternate with card-bound ones. Heavy window:
  0.0–2.5 ms idle, 99–100% busy — purely GPU-bound.
- [M] Heavy-window composition (run 7): d9978 107.0/107.8 ms; next passes
  10.5/11.9, 5.5/6.0, 5.9/5.4 ms; ~10 ms tail; top-16 sums 143.6/147.1 ms
  inside 188–206 ms. Light top-16 sums 33.9/38.6 ms inside 99 ms.
- [M] Frame-line fields: `5.4 on the GPU` is SUBMISSION_US[1] (the submitting
  thread's wait on the card), not GPU load; `56.6 copying back` is COPY_BACK[0]
  (the relay thread's landing time), of which ~44.8 ms waits for flights and
  ~53.2 ms is landing.
- [M] Relay already keeps one fetch in flight (`relay_worker`, drains the
  completed prefix, lands only flights whose host fences completed). A
  two-stage fetch was costed at 100–200 lines for 0–5% — declined.
- [M] Present path is timed end to end; FG stages 0.06/0.82/0.01 ms, upscaling
  0.81 ms, behind-lane wait 0.5 ms. Untimed remainder ≈25.2 ms: ~17 ms relay
  fetch (overlaps), ~2–6 ms DLSS-G + card steps, gaps/meter look-back.
- [M] The state flip is **one GPU dispatch changing its work**, localised
  (flip-analysis, five runs; `/home/sanjxz/vic-research/report-flip.md`): in
  every run it is one abrupt frame (its step 554–828 ms) at 7m04s–21m14s after
  process start and at frames 32,530–51,012 — neither wall time nor frame
  count. CPU counters are invariant (draws 4.7–5.0k, indirect executions
  4.8–5.2k, THIN 38–42k, title lists 218–219) and the entire step is
  `d9978c76c746d809` going **4.2 → 109 ms per single call** (run7; 4.3 →
  109–116 run6; 8–14 → 234–254 run3). Verified in the run7 log: 3.76–4.01 ms
  early, 105.88–122.31 ms late, one call either side. VRAM is unchanged at the
  flip instant in run7/6/3/b173821 — the budget/residency rise follows (run7
  +13.6 s, run3 +5 s) or never happens (run6), so it is downstream. No
  pipeline creation in any flip window and other GPU passes keep their times,
  so clocks/thermal are out. Hypothesis: the title changes what the dispatch
  does — its indirect group count, or the data/constants it reads. This is the
  single biggest question in the performance profile.
  **Discriminator (small, implement first):** accumulate `kind == 2` indirect
  groups into budget words 5/6 (`indirect.rs:144`), read and zero them beside
  the card notes (`host.rs:12779-12789`; widen the copy at `:12916` from 16 to
  24 bytes), print in the existing 5-s line (`host.rs:16540`) as "compute
  dispatches: the largest group count", then grep around the flip. Flat group
  counts → the data/constants changed; ~25× → the dispatch was enlarged.
  Cross-run nuance: run6's light floor was already 321 ms because its other
  raymarch pipeline `c519f7a7946e3702` ran 109.15 ms from world load while
  d9978 was 4.20 ms — so there the flip adds only d9978's ~105 ms; the flip
  step is always d9978's own change, not the frame's composition. There is no
  predictor: the last light bucket is normal.
- [F] The closest hardware data point outside this rig is the RTX 5070 Ti
  Laptop (Windows, 12 GB, `docs/findings.md`): in the world, median 383–410 ms;
  `preparing` 161–375 ms, the card 177–290 ms, copying back 57–85 ms (they
  overlap). Inside `preparing`, the largest item is a settle waiting for the
  card, 226–326 ms, and the blame line names one fill of upload memory waiting
  for shader writes declared over a 174 MB view extent (`descriptor/host.rs`
  `buffer_copy`). The whole-frame mechanism is the same as ours: the layer's
  CPU side and the card take turns, and movements of title/shader memory are
  the bill.

### What 30 fps actually requires

A 30 fps frame is 33.3 ms. The light window is 99 ms (3x over) and the heavy
window 188–206 ms (6x over); the card is the wall in both. In the heavy window
d9978 alone is 107 ms; even if it returned to its light-state 4 ms, the
remaining floor is 85–100 ms with no dominant pass, so cutting d9978 cannot by
itself reach 33 ms. The priority order that follows from the numbers is:
(1) understand the one-way flip at ~30 min and whether it is a title-side
quality ramp whose input we can keep in the light state — this is the only path
that could remove the 6x in one step; (2) d9978 and its input population;
(3) the structural floor of >50 small passes in the heavy window; (4) the
layer's ~15–17% overhead, which matters to the light/streaming scenes. Items
5–11 below are the supporting work for those four.

## 2. In-tree work: verify, enable, do not reimplement

These already exist; the job is to confirm they are on and measure them.

- VRAM budget: `LVINUX_VRAM_BUDGET_MB` is a **cap** on the driver budget, not a
  target. Setting it to 4,500 starved the pool and zeroed the title's card
  windows (`shadow.rs:768` returns 0 below 8 GiB; 9%/≤1024 MiB from 8 GiB),
  and without windows every draw reads the title's allocator over the bus
  (c519 went from ~100 ms to normal). Leave it unset. [M] The pools are
  already sized from the system's budget less a default 2,048 MB headroom
  (`LVINUX_VRAM_HEADROOM_MB`; `=0` restores the whole budget), the stability
  default against the driver's client-exit `btreeUnlink` oops at a full card
  (`docs/troubleshooting.md`, "Stopping the game").
- Card windows: `LVINUX_CARD_WINDOWS_MB` overrides the window size
  (`shadow.rs:740`); the discriminating experiment is budget 4,500 + windows
  855.
- Sweep-ahead settle (`LVINUX_SWEEP_AHEAD`), late-wait lists
  (`LVINUX_LATE_WAIT_LISTS`), relay copy/submit split (`LVINUX_RELAY_COPY`,
  `LVINUX_SUBMIT_SPLIT`) were all measured neutral; do not re-litigate without
  a new mechanism. [M]
- The F1 menu's `ITEMS` (`crates/lvinux-gpu/src/host/menu.rs`) and
  `docs/dlss.md` are the curated switch lists; new switches go there.

## 3. PortWatch builds (survey wave, 2026-12-04)

*Filled from the per-fork reports under `/home/sanjxz/vic-research/report-*.md`
(2026-12-04 wave; all surveyed rows filled).*

| Build | Repo | Head | Top adoptable mechanism | Evidence |
|---|---|---|---|---|
| VIctory-xmem | lobomfz/VIctory-xmem | 0fd7614b | memory-view invariant drop (`da45c04`), one legacy cbuffer load per row (`8b4ec00`), joined parts in one `ExecuteCommandLists` (`294219a`) | RGP: graphics-queue idle 2.1–7.8 ms/frame, all at submission boundaries (~45→19 boundaries) [M]; translator items unmeasured [F] |
| Darner | tyr0nsur/Darner (live upstream continuation) | e3dc83a1, v2026.12.03.02-47 | `readable_len` probe (`6dbe5dd`), RT page gather (`7a9d3fd`), `PRESENT_PACE` | `WrPushLock` up to 1.3 s/frame in xperf; 9.75 vs 8.90 fps; 76%→16% frames ≥10 ms apart [M] |
| ReVIctory | ReTerryDavis/ReVIctory | 01852c0d | SM 6.2 FP16 + packed-half chain preservation in the DXIL optimizer | No fps [C] — and **refused for d9978**: its disassembly has 546 `v_mul_legacy_f32`, 356 `v_fmac_f32`, **zero FP16 ops**, 0 `half` vs 7219 `float` in the DXIL dumps. The legacy multiply, not FP16, is the lever |
| mandy | bolado-dev/mandy-port (leaderboard repo DMCA'd) | 4c9728d | `HEAP_WORKER` texture pass on its own thread — the only structural gap; `CARD_BUFFERS_MIN_KB=64` | 6.2–6.7 → 8.65/9.50/9.53 world fps; card time 68.0→49.8 ms [S]; `RECORD_FAST`, `HEAP_SYNC_DRAWS` already ours |
| Eikkapine | devxdev/victory-amd (`eikkapine/jaxe` is a rebrand) | 5d91fde | `GUARDS` lock elision behind the `PROTECTED` bitmap; AVX2 `merge_piece`/`word_runs`; direct-mapped `DirectSrvCache` | `guard_wait` 3.0–21.6 ms; `heap_buffers` max 136.8→30.4 ms stacked [A, one rig] |
| longroad | Lesloo/longroad | 7110837 | HW RT soft reads via `read_into` instead of `readable_len` materialize (`231c2dd`, P0); tightest-fit allocator (`44e7d6a`); `BIG_NO_BACK_MB`; M0 waterfall (`ea1d83a`) | 1,584–4,490 soft-view mappings/10 s with RT on; Darner `fa0b1fc` 12.5–17.5→20–35 fps RT [F, RTX 5090]; allocator "freezes of seconds" [S] |
| sixmoon | srmooon/sixmoon (re-history of VIctory) | 6debe56, v1.2.5 | guards' lock released around `VirtualProtect` (port guard, absent here); `STORE_BESIDE`, `ASK_FIRST`/`ASK_EARLY` present but off | light 23.6→27.2 fps, heavy 17.9→19.9 fps combined [S, RTX 4070 Ti] |
| MiniVI | Androtim/MiniVI | 714cf5ff | descriptor WC metadata shadows (skip unchanged `write_volatile`, P0); list-thread lock sharding; per-list root/IA state cache; interp-live pass | 281 ms CPU/frame list threads, −16 ms/frame with all three cuts [S, 32 CPUs] |
| foxhound | readmet3xt-lab/foxhound | 5e44415b | `HOST_FLOAT` NVIDIA native float forms (P0); refresh fast path; `LOCK_TRIM`; thin-list caches | pipelines 50.7→40.3 / 44.4→36.5 ms; volumetric gather 5.0→1.2 ms; tiled lighting 4.1→0.2 ms [S, 12 GB RTX] |
| Leila | tshadofr/Leila | 9f22c1a | 32-patch series: dynamic-slot pressure trio (`0002`), RT-resolve no-wait (`0010`), title-owns rule | 279→54 ms while ~1,000 resolves compile [S] |
| LNX-victory | Linox-IDK/LNX-victory | 76a6e6f2 | not Linux: Windows 8 GB NVIDIA fork; order host float → dispatch slots → park/stand-ins → resident-at-create; every Wine/vkd3d item already ours | Fork's own order [S]; Linux lane empty |
| LowStutter | tiadiff/VIctory-NVIDIA-LowStutter | 97c32e33 (+790 commits on base `3fed39f8`) | texture hash cadence 8→64, cold textures, dynamic-slot batch release, procmem opt-in, async landing | 6.0→2.5 ms; 41→4.5 ms texture pass [M] |
| ScarlettEdge | clean-room C++ HLE (not VIctory) | 24570232 | probe-then-reset write watch; QPC frame-event min-heap pacing | 110 fps at 2,300 draws, no RT, Unity title [R]; Windows-only, ideas only |
| OpenScarlett | OpenCommunityEdition mirror (original DMCA'd) | e043ba44 | per-program `translation_salt`; runtime `hung-shaders.txt` quarantine; console rsqrt clamp | Warm-time/crash wins, no fps; their own RT run ~20 fps Matrix Awakens on RTX 5090 [R] |
| SlaktarnVI | Slaktarn/VIctory (PortWatch candidate) | 3e7f5dbd | wineserver view-tree patch; `WAIT_RESIDENT=0` under Wine; diagnostics tax | map/unmap 0.36→0.015 ms, 21 vs 8–11 fps; 6.7/3.9→12.6/12.3 fps; 20–30% diagnostics [S] |
| vesper | monte-alt/vesper | eeb066dd | per-site `s_barrier` narrowing (default on); close-time refresh compaction; in-place CBV tables; `EXT_FOLD`/`MEM_FWD` passes | Barrier-mode unit tests (9/11/13); no fps [S]; AMD-tuned, host-neutral items only |
| Project-VI | Marvisak/VIctory fork | 6ec9ffd | `target-cpu=x86-64-v3`; PGO; `release_slots` VRAM-leak fix; GPU view marks | Leak fix is upstream #3505; PGO unmeasured here [C] |
| tapin | crbns/victory-tapin | fe0e108d | `MASK_PHI_SAME` (uniform-mask joins), `EXCHANGE_JOIN`, pool drain/compaction, `CARD_STEPS_LEAN` | Decal classification 148→36 barriers; 951 programs change, all validate; 48.5→45 ms/frame [S] |
| Linux lineage (beqren/DevLazo) | beqren/DevLazo Linux docs + Wine patches | — | premise corrected: landing-time slot release already ours (`ddcacccd`, `4ad8b9b4`); Proton doc already newer here | Verified line-by-line; no port |
| NVIctory | n-romanovich/NVIctory | 07638822 | async builder PSOs; texture queue fresh-first; 16 MiB UAV pool; fault drain 2048/frame; frame clock | At 0.6–1.0 fps: uploads ~515→838/frame, 6,881→33 null, p50 468→376 ms [S]; 4K journal, not our rig |
| Upstream `main` | trustno1-coder/VIctory-NVIDIA | 5fabb46e (we are 16 ahead / 55 behind) | slot-eviction family (`5a1c053f`…`7a216250`, off-thread look, 4096-entry table); play defaults `075750a4` (drops #3838 copy-back classes + `COMPILE_MEMORY=0`); send-spare trim (`697590ad`,`1ecaa98a`,`8b801739`); packed-word NaN fix (`033c372c`); 512 MB low-4 GiB spare (`9e405ccb`) | eviction removes 57–104 ms/sweep off the submitting thread (16 GB RTX 4080, 4K; 28–79 ms/s on 8 GB) [F]; send trim removes ~71 ms/s of makes/re-page-ins [F]; [`.md` report-upstream55] |

## 4. Upstream integration — Darner is the live continuation

Darner (`tyr0nsur/Darner`, GPL-3.0) is VIctory-NVIDIA renamed, not a different
architecture: same crates (`darner-*` = `victory-*`), same native execution,
HLE, D3D12.X and GFX10 → DXIL; the rebrand renames every switch (`DARNER_*`).
It is ~3 tags ahead of our HEAD (`v2026.12.03.02-47-ge3dc83a1` vs
`v2026.11.30.01-17`) and carries ~100 files absent from our working tree.
Its full history is fetched into this repo as `refs/darner/main` (2026-12-04),
so `git show <sha>` works for every commit below.

**No merge base.** Darner's history was squashed/rebased at its 2026-12-01
mirror snapshot (`02c8969`), so the trees are independently rooted (ours 3717
commits, theirs 629) and `git merge` is impossible. Whole-tree diff vs our
HEAD: 570 files, +123,338/−31,259. Integration is file-level porting with
adaptation to our structures — never a paste of renamed identifiers.
Full ranked list: `/home/sanjxz/vic-research/darner-diff.md`.

Port list, ranked by effect on the submitting-thread wall:

- **P0, RT CPU stalls.** `6dbe5dd`: `readable_len` probes one byte per 4 KiB
  page through `crate::safecopy` instead of `VirtualQuery`, which walks the
  page tables to the region's end under the process's address-space lock; on
  an xperf trace (RTX 4080, HW RT) title threads sat in `WrPushLock`, readied
  from `MiUnlockVadShared`, up to **1.3 s a frame** while BVH structure
  rehydrated. `7a9d3fd`: a page-mapping copy's unmapped pages leave the RT
  tables once at its end — A/B median **9.75 vs 8.90 fps**. `fadbb6b`: BLAS
  inputs read without host views, BLAS/meshlet buffers in shared memory
  (+904 lines; structural, adopt after the first two).
- **P1, present and submit.** `PRESENT_PACE` (`host/pace.rs`, on): an early
  present is held on its own thread to the frames' mean interval — frames
  ≥10 ms from the previous 76% → 16%, p95 64.2 → 46.7 ms, slowest 1% 10.6 →
  13.6 fps, mean unchanged. `ASK_FAST` (off): `GetWriteWatch(0)` on the submit
  thread with the reset deferred to a helper — 70–105 µs → **8.8 µs** per busy
  call; Win32 semantics, measure under Wine first. `SUBMIT_PIPE` (off):
  one collector thread for the line's askings, ~2.8 ms/frame in
  `Host::submit`. `SWEEP_OFF_THREAD` (off): the once-a-second sweep on a
  below-normal thread — sweep 56–67 ms median, 130–242 ms worst. **Ported**
  (`host/sweeper.rs`, 625 lines, sliced 5 ms passes, newest-wins, inline
  fallback; 8 tests + 2 sabotage red lines). `ASYNC_PRELUDES`
  (on): prelude recording on a dedicated worker. `SPLIT=2`: race-free split
  send (mode 1 leaves stale-constant and wrong-frame paths). `STREAM_RETIRE`
  (off for device-removal risk): −1.9 ms, +0.5 fps. `FAST_PUBLISH` (off):
  +0.3–0.9 fps and −2.5 GB working set; a race can miss a title write.
- **Correctness that gates the thin path.** `texture/hoist.rs` +
  `host/heap_order.rs` (`623f176`, `1228529`, `de6a20f`): texture uploads and
  heap refreshes claimed in submission order; prevents black-skin/no-alpha
  frames under `THIN`, waits cost 30–55 ms/s. `descriptor.rs`
  `sync_record_parts` (`7a2c516`, port of foxhound PR 504): records crossing a
  watch-page boundary get a part of their own.
- **Startup.** Pipeline-library translator stamp (`34b0ba7`, `b5719f2`): do
  not load a library another build's translator wrote — preload 80 min stale
  vs 10 min empty (#188).

Policy gate: `cargo xtask policy` was red on our branch (2026-12-04) after
`698ab79e` embedded 0x118 bytes of loose metadata as a hex run in
`crates/lvinux-shader/src/native.rs`; restored by porting upstream `42962728`
(the same shape rebuilt from `record()` at `native.rs:1660`, byte-identical
blob) and moving the untracked `vkd3d-proton.cache*` run artefacts to
`/home/sanjxz/vic-static/run-artefacts/`. Verified green: 473 files ok. Those
caches must never be staged.

## 5. Shader-translator levers

- R1a exact-RDNA float emulation: `LVINUX_HOST_RDNA=1` + `LVINUX_RDNA_FLOAT`
  (bitset; 15 = all, 0 = off). Falsifier: offline emit probe showing >5%
  instruction loss before any A/B. [M/T] Caution: on the RX 7900 XTX the same
  exact-RDNA float rules cost only **0.8 ms** a frame (`docs/findings.md`,
  "Measured and not worth it"), so if d9978's probe shows a small instruction
  delta, the A/B should not be run at all — find where d9978's time actually
  goes first.
- FORCE_LOOP A/B for the d9978 loops (`VKD3D_SHADER_QUIRKS=c30b5d2a2e27d37a`).
- Gather-order / dependent-texture scheduling for d9978; last on the list
  because the shader is stall-bound, not issue-bound.
- Instruction-count parity: DXIL is 2.76x native; the excess is float emulation
  plus control-flow lowering. Track per-construct counts in the emit tests.
- **`HOST_FLOAT` — NVIDIA-native float forms (foxhound `d74522e9`, P0).** Where
  the RDNA form is bit-exact on the host (`MAX_MIN|LEGACY|MED3|ZERO_SIGN`,
  never `FRACT`), keep it native instead of emulating; set at host creation,
  keyed into the shader cache. Fork's own 12 GB RTX numbers: pipelines
  50.7→40.3 / 44.4→36.5 ms (2 of 4 replays), volumetric gather 5.0→1.2 and
  3.3→0.9 ms, tiled lighting 4.1→0.2 and 2.6→0.2 ms. [F] Ours has only the
  AMD path (`emit::rdna_float`, `lower::set_host_rdna`); the port is a
  flag + setter + fifth bit + `host_float()` + the `host_settings()` cache
  key + the fork's `valu_tests` case. LNX-victory reaches the same conclusion
  first in its own port order.
- **Uniform-mask joins (tapin `LVINUX_MASK_PHI_SAME`).** Lane-mask joins of
  one block that join the same masks on every edge collapse to one mask, so
  waterfall loops over per-lane descriptors prove uniform and lose group
  barriers: decal classification 148→36 barriers, 951 programs change and all
  validate, title graphics 48.5→45 ms/frame. [F] Ours has the same
  `Join`/`PhiJoin` machinery (`structure.rs:709,720`) and no `same_phis()`.
  Companion `EXCHANGE_JOIN` (`~35 lines`, first-lane read in one exchange
  instead of two) measured with it.
- **Per-site `s_barrier` narrowing (vesper, default on there).** We emit a
  fixed `1|2|8` (UAV) or `1|8` mode at every `s_barrier`
  (`lower.rs`, the `s_barrier` arm); Vesper walks CFG UAV-write reachability plus console
  `s_waitcnt` flags and emits the minimal mode per site (unit tests expect
  modes 9, 11, 13). No fps number; host-neutral and soundness-sensitive — port
  with its four mode tests and sabotage them. Changes the translator version.
- **xmem translator items (`da45c04`, `8b4ec00`).** Drop the
  `& !MEMORY_READ_ONLY` mask before the empty-memory compare and use
  `IMax(number, 0)` instead of `SLT`+`select` on stores; one
  `cbufferLoadLegacy.i32` per 4-dword row with lazy extracts instead of one
  load per word. Unmeasured (census tests only); batch all DXIL-changing ports
  into one `TRANSLATOR_VERSION` bump so the cache invalidates once.
- **Interp-live pass (MiniVI `32f3e00`, `LVINUX_OPT_INTERP_LIVE`).**
  Evaluate only interpolants whose value is live (phi-aware) and skip dead
  first halves (`io.rs`). Pure shader-side, helps 1440p fill; needs the env key
  in the translator cache key. Unmeasured in-fork. [C]
- **Paired-programs fallback (Leila `0008` `Lc3b6cc81`).** Ours emits the
  paired form only for names in `LVINUX_PAIRED_FOR` (`lower/analysis.rs`, `parse_paired_for`);
  Leila falls back generally, translating 23 more refused programs. Coverage,
  not fps — pass it through the same cache bump.
- **Scalar-loop skip in the IR (Leila `0002`, `ir.rs:777-790`).** Their
  `without_skips(..., loops_kept)` can keep scalar loops; our `ir.rs:794`
  two-arg form can leave 4,096-barrier loops (water tiles). Add only after a
  census shows such loops still emitted. [F]
- **Legacy-multiply family — ported (2026-12-04, `int-shader`).** The d9978
  census (546 legacy muls, 0 FP16) made these the only shader levers with a
  target here: `LVINUX_LICM_CBUF` (default 1; 2 also handles),
  `Module::assumed_finite` (Darner `de329bf` bits 1/2/4/8/16),
  `Module::bitcast_source` so the `x*x` form is reachable in our lowering
  (each operand was cast separately before), `LVINUX_LEGACY_MUL_FORMS`
  (off unless `1`), `LVINUX_LEGACY_FINITE` (default 0 — head reverted it in
  `a3ac0c7a`), `LVINUX_MOVREL_WATERFALL` (on unless `0`, M0-loop proof),
  and `LVINUX_SHADER_LOOP_LIMIT_OF` (default
  `7b2c3c1db2298f44:1024`, the title's CS_ShadowTileBalanceRTCost). 366 shader
  tests green (baseline 360), seven sabotage proofs. All five switches are in
  the live cache key (`shader_cache::KEYED`, 51→56; the test
  `every_switch_of_the_translator_is_in_the_key` is the guard; the key that
  matters is `shader_cache::build`). [F→M]
- **Vesper bitcode passes (`fef826f`) — covered, nothing to port.** Their
  `EXT_FOLD`/`MEM_FWD` name algebraic, bitwise, shift and compare folds,
  alias-aware private-global forwarding, shared-memory load reuse and
  overwritten-store elimination; ours are the same capabilities under other
  names: `FOLD` and `LOADS` (`opt.rs:62-70`, default-on) and the tracked
  non-escaping private globals (`opt.rs:294-299`, tests `:5854, :5940`). A
  rule the fork has and we do not would need its own measurement and
  `LVINUX_SHADER_OPT` gate. [C]
- **Code-table start (CNF-Larp clamp) — ported (2026-12-05, `impl-clamp`).**
  The fork slices each program's constant table at the instruction end (guard
  `code_end < code.len()` in its `code_dword`, `larp-shader/src/emit/
  lower.rs:2873-2878`); on a captured d9978-class program the table falls
  18,368 → 632 B per thread (29.06×) and the container 91,352 → 64,744 B, so
  d9978's reads hit the post-code pool (old indices 4436-4442 = new 0-6). Ours:
  `code_table_first` (`lower.rs:1424`) takes the same length guard,
  `code_table_start_with_len` (`:1434`) the container length, call site passes
  `code.len()` (`:2091`). The code default stays off (a native-Windows RTX
  3080 Ti measured 76-224 ms of card time instead of 18-19 with the whole
  table, `ce27154a`); the play profile turns it on (`apps/lvinux/src/
  play.rs:130-133`, `scripts/play-foxhound.ps1:161-166`) and the switch is in
  the shader cache key (`shader_cache.rs:110`). Four new tests
  (`code_table_tests`) plus four existing green; sabotage (drop the length
  guard) turned two red. [F→M] A/B: matrix run A vs B, reading d9978's card
  time (55 ms mean / 98 ms late is the target).

## 6. Host, relay, present — including what was refuted

- Relay one-in-flight is already there; two-stage fetch declined (0–5%).
- Present-path untimed remainder requires instrumentation before any code change
  (relay fetch copy list, card-step lists, present-list GPU split, DLSS-G work).
- CPU cuts only help the light/streaming phase; the heavy phase is 99–100%
  card-bound. Prioritise card-side ms.
- **Already in our tree** (verified 2026-12-04): the descriptor-slot taken set
  is a lock-free bitset searched 64 slots at a time (`descriptor/host.rs:32-60`
  — "a pass that went through a set of 70,000 under its lock kept everyone who
  writes slots waiting"), and the empty pipeline library is created with a null
  blob (`pipeline/library.rs:712-719`, `null_when_empty`). DevLazo/VIctory-linux
  lists both as fixes; we do not need them.
- **Slots given back when the card ran a flight — already ours.** DevLazo's
  `tables_landed` premise was checked against this tree (2026-12-04): HEAD
  already releases at both landing paths via `Detached::release_tables` /
  `release_landed_slots` (`host.rs:9529,9593,10247`; commits `ddcacccd`,
  `4ad8b9b4`). No port. LowStutter's later batch-release change (`8ab52551`,
  one heap lock per heap/id instead of per range) is a separate optimisation
  and **landed** in the texture lane: `release_dynamic_slots` now makes one
  `release_dynamic_batch` call + clear instead of one `release_dynamic` per
  range, with a call-count test and the per-range loop as the sabotage
  (`draw.rs:8347`). [F→M]
- DevLazo's submit-path `Vec` reservations (`host.rs`, `host/card_steps.rs`)
  are cheap to inspect; check whether ours already reserve. [C]
- DevLazo's "tried, did not help" table is worth heeding: `CARD_BUFFERS_MIN_MB=1`
  (8.8 → 6.6 fps), `TEXTURE_ROOM_PERCENT=80` (worse pop-in, more system memory),
  `LVINUX_INPLACE` (the GPU cannot read section views in place under Wine),
  raising `LVINUX_DYNAMIC_SLOTS` (heap already at its limit), and ray tracing
  at 1–2 fps on RADV. [F]
- **Texture pass on its own thread (mandy `HEAP_WORKER`).** The one structural
  item mandy has and we lack: its texture pass moves off the submitting thread
  (6.2–6.7 → 8.65/9.50/9.53 world fps in the fork's history). Our equivalents
  cap the pass at 8 ms (`TEXSPK_PASS_MS`, `draw.rs:8228`) and run buffer views
  aside (`host/aside.rs`). Bigger change; evaluate after the current hot-path
  fixes. [F]
- **Streaming-priority and PSO-order items (NVIctory `main`).** Texture queue
  serves fresh NULL slots before `again` rechecks (uploads ~515→838/frame,
  null-in-queue 6,881→33, −20% p50 at 0.6–1.0 fps); builder PSOs queued and
  promoted instead of compiled synchronously (20.3 s of 53 compiles blocking
  the first builder dispatch); fault drain 2,048/frame with 128 KiB prefetch;
  frame clock virtualises the title's wall-clock budget. [F, their 4K
  journal] Our `again`-first order has the same starvation shape
  (`descriptor/host.rs:1652-1669`).
- **Slot eviction off the submitting thread — ported (2026-12-04,
  `int-slotlook`; upstream `5a1c053f`, `8c82f6e4`, `846517fd`, `1de7f34f`,
  `a0f5fc32`, `7a216250`).** The eviction look runs on a `lvinux-slot-look`
  thread over 4096-entry table parts; `LVINUX_SLOT_EVICT=1` (default off,
  read with `asked_for!` so `LVINUX_AB` works) with a sticky inline fallback
  when the thread cannot spawn. Carries the descriptor-identity revalidation
  and the `slots_showing` 6-tuple key fixup, plus the `unmapped_only`
  host-pressure policy. In-fork it removes 57–104 ms of every sweep from the
  submitting thread (16 GB RTX 4080, 4K; 28–79 ms/s on 8 GB) [F]; ours is not
  A/B-run yet. Evidence: 5 tests green under wine, sabotage red lines, xwin
  check clean.
- **List-thread lock sharding — ported in part (2026-12-04, `int-listcpu`;
  MiniVI `5bfc066`).** In-fork: per-thread `PLACED_SEEN` cache, sharded
  `VIEWS`, sharded shadow tables; 281 ms CPU/frame at 8 list threads and
  **−16 ms/frame** with all three on 32 logical CPUs (14 on 12) [F]. Ours now:
  `LVINUX_PLACED_SEEN` and `LVINUX_VIEWS_SHARDED` (both default-on, `=0`
  restores the old path) implemented in `listcpu.rs` — a 1024-slot
  per-thread placed-texture cache and a 17-lock `ReadMostly` around `VIEWS`.
  The shadow-table shard is not ported. Evidence: 6 tests green under wine,
  3 sabotage red lines, descriptor suite 17/17 under both switch states, xwin
  check clean. Not A/B-run.
- **Per-list root/IA state cache (MiniVI `0c7679d`, `LVINUX_STATE_CACHE`).**
  Caches root signature, root bindings and IA state per command list and
  elides repeated `Set*Root*`/`IASet*` (every draw emits binds here,
  `draw.rs:2911-3058`). [C]
- **Close-time refresh compaction (vesper `faf3d56`).** Each list merges its
  `Step::Refresh` runs into `RefreshRanges` on its own recording thread at
  `close()`; submit just concatenates. We rescan every run's deferred copies on
  the submit thread, twice with `ASK_FIRST` (`host.rs:10389,10535` →
  `copy_spans :14207`). Pure host, low risk.
- **Joined parts in one `ExecuteCommandLists` (xmem `294219a`,
  `LVINUX_PARTS_ONE_CALL`, off upstream).** A flight's joined parts go in one
  call, a pooled list with a global barrier between parts: RGP shows
  graphics-queue idle 2.1–7.8 ms/frame, all at submission boundaries (~45
  calls/frame, ~8 µs each; → ~19 boundaries). Needs enhanced barriers (ours has
  them, `host/place.rs:169`) and the fork's vkd3d caveat: first-use layout
  transitions at call start, placed RT/depth are the alias risk. [F]
- **Dynamic-slot pressure trio (Leila `0002`, P0).** Thin-list gate parks
  translating workers while slots are short (`list/thin.rs`), `wait_for_slots`
  waits for the next slot landing **without the submission lock**
  (`host.rs:3725`), and the per-list **longest** table copy is cached instead of
  an exact `(table, n, hash)` triple (`draw.rs:4561`). Measured together:
  submitting thread **48→13 ms/frame** at 9–12k draws with RT on, 15–340
  draws/frame dropped in 15/106 s, settle frames 92.7/25.7 idle vs 68.1/3.1 ms.
  Ours settles under the lock (`draw.rs:6194-6198`) and keys exact triples
  (`draw.rs:693`); our `PORTABLE_DYNAMIC_DEFAULT` is 393,216 slots vs Leila's
  262,144, so measure the pressure counters before porting. [F]
- **Title-owns-the-copy rule (Leila `0010`, `Lf5c01e06`).** Tables whose copy
  is the title's own memory go in place (`placed_is_titles`); ours has no
  shortcut (`host/place.rs:245,261`). Median 88.5→73.9 ms at a save; waits
  6–21→2–4 ms. [F]
- **Ordering and acknowledgment switches already carried but off (sixmoon).**
  `LVINUX_ASK_FIRST=1`/`ASK_EARLY=2` alone: 24.0→26.6 fps mid band,
  23.4→23.9 heaviest, preparing 30.1→28.8 ms; `STORE_BESIDE=1`; the port guard
  (item 8 in §10). No code, just defaults, once A/B'd on our runner.
- **DStorage worker plan (LowStutter `e65df0a4`) — ported.** When the workers
  would share the frame's processors, a quarter of them (clamped 2..8) run at
  normal priority (0) and the rest are not started; otherwise free workers at
  below-normal (−1). The ported test names `shared_workers` explicitly: the
  source plan is the quarter at priority 0, not a per-thread split. Switch
  `LVINUX_DSTORAGE_PRIORITY` — unset = rule on, `=0` = old behaviour
  (deliberate divergence from the fork, which reads 0 as an override), other
  values clamp the priority override; `LVINUX_DSTORAGE_WORKERS=n` overrides
  the count. 4 tests + 2 sabotage red lines. [F→M]
- **List-thread cut set (longroad `afc97b9`).** Retirement counted per 64, an
  8-byte `AddressHash` per round, one map lookup, `clear_twin` pre-check and
  dynamic slots in runs of 64; six translating threads were 93% each, ~40 ms of
  a 42 ms frame. Ours has the pre-fix shapes (`host.rs:13372` byte-wise hash,
  `:1077,1093` per-retire count, `descriptor/host.rs:3652,5526`). [F]

## 7. Memory, VRAM, descriptors

- Window policy (above) is the single largest VRAM lever measured. [M]
- **Texture refresh hashing cadence (LowStutter `6ea9c0f8` + `53c19749`) —
  ported.** Guarded no-write textures hash every 64th frame
  (`HASH_EVERY = 64`, overridable with `LVINUX_TEXTURE_HASH_EVERY`, read
  once; 0/unparsable falls back to 64), and new textures start cold (the
  hot-start block is gone). Fork numbers: texture pass 6.0→2.5 ms; the first
  5 s after a load 41→4.5 ms. Tests + sabotage (`HASH_EVERY=8`, red at
  `texture.rs:4307`). [F→M]
- **Process-memory walk opt-in (LowStutter `0e031c1e`) — ported.** The walk
  runs only with `LVINUX_PROCMEM_WALK=1`; it holds the address-space lock and
  was a 0.3–1.1 s hitch every 5 s (#4315). [F→M]
- Slot eviction, descriptor identity checks and send trimming are in the 55
  upstream commits; integrate, do not reinvent. [C→verify]
- Budget arithmetic: `host.rs:18210` caps `own.Budget` with the switch; 9500+
  is effectively off because the driver budget is ~8,875–9,500 MB. [M]
- **Tightest-fit placement instead of first-fit (longroad `44e7d6a`, port of
  foxhound `b90bb90c`).** `pool.rs:150,228,333` choose the tightest piece and
  stop counting resting pieces as room; `texture_room` at `:437`. The fork's
  note: without it the card "ran past its budget while moving, with freezes of
  seconds". Ours is first-fit (`pool.rs:243`), adds resting pieces to
  `free_bytes` (`:494`) and feeds that to the 97% budget check
  (`resource.rs:1916`, `draw.rs:4276`). Structural; measure
  over-budget seconds before and after. [F]
- **`BIG_NO_BACK_MB` (longroad `ea580ea`, P1 experiment).** Shader writes in
  card-memory copies ≥ N MB stay on the card regardless of memory kind; the
  title's 174 MB heap is cacheable and comparing/merging it back is
  8.7–13 ms/frame on the submitting thread with RT on. Ours disables
  `wc_no_back` whenever HW RT is requested (`shadow.rs:4471`), so RT has no
  no-back path. [F]
- **Descriptor WC metadata shadows (MiniVI `25d7565`, from ReVIctory
  `1ee967b`).** RAM shadows of the stride/address mirror tables skip the
  write-combining `write_volatile` when the value is unchanged; small,
  portable, P0 in the fork's list. Being ported in the descriptor lane with a
  unit test and sabotage proof. **Ported** (2026-12-04): per-`HostHeap`
  `stride_shadow`/`address_shadow`, unconditional (the fork has no switch),
  no stale state by construction (a recreated heap builds new shadows);
  tests `unchanged_stride_words_skip_the_store` /
  `unchanged_view_addresses_skip_the_store` with sabotage red lines. [M]
- **Small placed-UAV pool (NVIctory `f5e0eba`).** Committed resources per
  `uav_buffer` are replaced by a shared pool of ≤64 KiB placed UAVs; our
  `uav_pool.rs` already prices create+fence at 0.30–1.60 ms per resource. [F]
- **Texture park (LowStutter `3f5e236e`, LNX `LVINUX_TEX_PARK`, fork
  default on).** Whole copies parked in PC memory over 0.9× budget and
  returned whole when used; downtown RTX 5070: committed 29.4–29.6 vs 33.3 GB,
  same fps and card time. [F] Needs the residency accounting; our f18 state
  (11,780/12,227 MiB used, 52 MiB free, 5,137 textures waiting) is the target.
- **Residency waits are pointless under Wine (Slaktarn PR #40, unmerged).**
  vkd3d binds memory at creation, so `LVINUX_WAIT_RESIDENT=0` under Wine
  only: 6.7/3.9 fps → **12.6/12.3** (RX 6900 XT, one machine). Our switch
  exists (`host.rs:253-283`) and `victory_hle::on_wine()` exists
  (`xmem.rs:46-53`) but `victory-gpu` cannot call `victory-hle` — duplicate the
  `wine_get_version` probe. Keep the Windows default (2026-11-25 device
  losses). A/B under our Proton before defaulting.
- **Texture detail drop riding held levels (CNF-Larp `texture_detail`) —
  ported (2026-12-05, `impl-cardmem`).** Host copies of streamed textures
  begin 0-2 mip levels below the level the title's view chose
  (`LVINUX_TEXTURE_DETAIL`, default 0 = full; live F1 item, `host/menu.rs:
  286`), cutting both the bytes a copy reads and the card memory it holds —
  the 12 GB remedy the 24 GB reference card did not need. It rides the
  existing held/`base_level` path (`resource.rs:1602,1619,1671,1895,2363`),
  cannot cut targets, volumes, MSAA, slice arrays or one-level chains
  (`droppable`), and with levels-on-demand (`tiles`) it says so and does
  nothing. Accounting uses the smaller copy's own `levels_from(base)`, so
  `host.bytes`/`HELD`/`room()` need no second counter. Six tests in
  `cardmem.rs`; sabotage `texture_drop()`→0 turned five red, removing the
  clamp one. [F→M] A/B: matrix run D.

## 8. Bridge and driver

- Proton-CachyOS-vkd3dm is the runner the numbers were taken on. Its
  `vkd3d-proton/version` reads `0bb64c56 (vkd3d-1.1-5656-g0bb64c5)`, but that
  file is stale: measured 2026-12-05, the installed pair is `d3d12core.dll`
  20,579,977 B and `d3d12.dll` 624,441 B (mtime 2026-11-30 15:11), against
  6.34–6.38 MB release builds (Latest 6,336,512; nightly 6,377,472). It is a
  **debug/unoptimized vkd3d 3.2.0 build** at or after `71cae091` and at or
  before tag `v3.2` (`16ff748`); the 594.4 ms baseline therefore ran debug with
  the descriptor heap and heap robustness on. Re-baseline on a release build
  before tuning. The NVIDIA driver is now 620.85.02. The installation reports
  `cachyos-11.0-20261015-slr`, Wine 11.0 64-bit — it predates both Wine patches
  below. The bridge survey recommends master
  `71cae091` or newer rather than the 3.1/3.2 releases for this title's RT;
  `0bb64c56` is 2026-10-13, six weeks *before* it. No build needed: the
  installed `Proton-CachyOS 11.0-20261129-nightly`
  (`cachyos-11.0-20261129-base-233-gcbf88981`) already ships vkd3d-proton
  `71cae091` (2026-11-25), and `UMU-Proton-11.0-2e-x86_64` ships `212991fc`.
  A/B the nightly runner on the same build first; also check whether its newer
  wineserver already carries the view-tree fix (`3217449b1f`), which would
  make the hand-built wineserver unnecessary.
- **Wine server memory-view tree (largest known Linux-side lever).** Stock Wine
  finds a memory view by walking every view of the process on each map/unmap
  (Wine bug 60868, fixed upstream in `3217449b1f`, absent from Proton
  Experimental 11.0-20261112). The title keeps tens of thousands of views
  (90,000–136,000 live, ~1,000 map/unmap a second; the searches took 37–43% of a
  core in `perf` and everything waiting on wineserver waited behind them).
  Two published patches, from the same Wine commit as the Proton in use:
  - `patches/wine-server-view-tree.patch` — a red-black tree of views keyed by
    process and base address, from CachyOS/wine-cachyos. DevLazo/VIctory-linux
    measured **~4.7 → ~10.6 fps** with it; the RTX 4090 rig measured
    **19.1/19.3 vs 13.7/15.3**, preparing **30 vs 54–88 ms**. [F]
  - `patches/wine-ntdll-virtualquery-placeholder.patch` — `VirtualQuery` on a
    free placeholder answers without walking every page under Wine's memory
    lock; light views 17.3 → 18.1 fps. [F]
  Build recipe (DevLazo README): from the Proton's exact Wine commit,
  `autoreconf -fi`, `tools/make_specfiles`, `tools/make_requests`, configure
  64-bit, `make server/wineserver dlls/ntdll/ntdll.so`; copy Proton to a
  private folder and replace `files/bin/wineserver` and
  `files/lib/wine/x86_64-unix/ntdll.so`. The wineserver and Proton must match,
  so never run the same prefix with stock Proton while the game runs. Copies of
  both patches are in `/home/sanjxz/vic-static/`. Check whether our
  Proton-CachyOS build (CachyOS-11.0-100, Oct 15) already carries
  `3217449b1f` — it probably does not.
- Xid 13/109 workaround: `VKD3D_DISABLE_EXTENSIONS=VK_NV_raw_access_chains`
  (32-bit offset wrap reads 4 GiB past a buffer; canonical #542, fork #1199).
  Xid 31 in `int_chase`: `VKD3D_CONFIG=no_descriptor_heap` (vkd3d-proton#3197;
  master enabled `VK_EXT_descriptor_heap` by default on 2026-10-22). Neither had
  a measurable frame-rate cost on the 4090 rig. [F]
- Shader disk cache must be set explicitly under umu-run: `__GL_SHADER_DISK_CACHE=1`,
  `__GL_SHADER_DISK_CACHE_PATH`, `__GL_SHADER_DISK_CACHE_SIZE` (under 4 GiB;
  16 GiB silently left the cache unwritten), `VKD3D_SHADER_CACHE_PATH`. [F]
- **Packed-word NaN fix (upstream `033c372c`).** NVIDIA NaN bits in the
  R9G9B9E5 → R32_UINT store path became 0, giving black splotches; the fix
  emits `textureStore.i32` (`lower.rs`, the packed-word store path). Directly
  relevant to the 5070 and it changes emitted DXIL — fold it into the same
  translator bump as the other shader ports. [F]
- **Upstream play defaults (`075750a4`, `ba69a9b6`).** The upstream preset
  drops the #3838 copy-back classes (faces/hair pulled to a point on every
  card, RT on/off; once worth ~1 fps) and `COMPILE_MEMORY=0`; the local
  `SAMPLED_MARKS=0` line measured **62.8→52.1 ms card time** at native 1440p
  (RTX 3090). Do not take `ba69a9b6`'s port default — ours is already off.
- **Send-spare trim (`697590ad`, `1ecaa98a`, `8b801739`).** Removes ~71 ms/s
  of makes and repeated 8–64 MiB spare-buffer/page-in churn; 16 MiB floor,
  >256 MiB never kept. [F] A/B `LVINUX_SEND_KEEP_SECONDS=10`/`0`.
- **512 MB low-4 GiB spare (`9e405ccb`).** Reliability: Streamline/NGX
  fragment the low address space with frame generation (#4043). [F]
- **Driver 620.85.02 has no documented RT path change** (release notes: "minor
  bug fixes and improvements"); every pre-2026-12-04 number is re-baselined
  before deltas are trusted. [C]
- **Wineserver view-tree patch: duplicate-base hazard and self-check.**
  Slaktarn's GE-Proton11-14 crashed on views sharing a base without a list
  fallback (#12); carry the fallback. Their xmem variant also ships
  `LVINUX_WINE_VIEW_PROFILE=1`, which every 32nd lookup compares tree vs old
  list walk and prints differences — take it as the built-in sabotage
  detector when rebasing onto a new Proton (ours is cachyos-11.0-20261015 and
  predates the patch base, so the rebase is against CachyOS source, not the
  installed dll). [F]
- DXC is mandatory under this prefix (`LVINUX_DXC=...dxcompiler.dll`) or the
  helper shaders fail and the picture is black. [F]
- DLSS SR is measured working under Proton (RTX 3080/4090, Streamline
  2.14.16 / NGX 310.9.16, `PROTON_ENABLE_NVAPI=1`); FG needs RTX 40+; Reflex
  forwards through `VK_NV_low_latency2`. Latency, not render rate. [F]
- The rest of the vkd3d/proton switches are catalogued in the bridge research
  report (`report-bridge.md`).

## 9. Research frontiers

- **Ozaki / INT8 accumulation**: [T+verdict] FP32-accurate Ozaki needs k=4 →
  10 INT8 GEMMs; on this SKU INT8 tensor is ~8x FP32 (247 vs 30.9 TOPS), so
  emulated FP32 is **0.80x at best** — and the INT8 tensor pipe is not exposed
  on this stack, leaving DP4A at ~2x → 10 GEMMs = 0.2x. d9978 has no matrix
  shape and moves ~1.8 KB/px (6.6 GB/frame at 1440p): it is memory-bound, so
  fewer FLOPs cannot help it. CUDA interop under Proton/vkd3d is not
  injectable. Verdict: no. Full arithmetic:
  `/home/sanjxz/vic-research/report-ozaki.md`.
- **SER**: ray-generation-only (needs DispatchRays); our 14 lifted ray-query
  programs use inline RayQuery. Not applicable without changing the title's
  dispatch model.
- **DLSS RR** needs engine guide data (normals, motion vectors, material IDs)
  the title does not hand us. Preconditions to verify in the RT literature
  report.
- **RT-feature literature, resolved (`report-rtlit` in the 2026-12-04 wave).**
  With d9978 (75% of the heavy frame) containing no rays at all, every
  RT-feature lever is bounded by the remaining RT passes (largest 24.8 ms):
  - OMM: −55% TraceMain / −55% SharcUpdate on an RTX 5080 (Indiana Jones,
    4K DLSS-RR) — needs title alpha/UV data and a DispatchRays model we do
    not have. Rejected for now. [C]
  - SER: 25% cheaper TraceMain, needs SM 6.9 hit objects; our emitter caps at
    SM 6.6 and the title uses inline RayQuery. Rejected. [C]
  - Ray sorting/compaction: 1.3–2.0× kernel speed but cannot restructure the
    title's raygen; net ≤1. [T]
  - ReSTIR / NRD / DLSS-RR: need a path tracer / a noisy signal with guides the
    title does not expose. NRD at 1440p RTX 4080 costs 2.55–3.25 ms per
    method; the title already reconstructs. Rejected. [C]
  - BLAS compaction: −41% RTAS memory (1027→606 MB), no fps claim; VRAM is
    not the wall. Low priority. [C]
  - What would change this: a title build that issues DispatchRays with
    alpha-tested geometry; evidence d9978 scales with pixels (then resolution,
    not RT features, is the lever). Both are worth one cheap experiment each
    (roadmap R0a's render-scale probe, and the RT-pass split in §10).

## 10. Experiment queue (next runs)

Wave 1 (after the integration gates: xwin workspace check, clippy
`-D warnings`, shader tests, `cargo xtask policy`):

**The GPU-side experiment that ranks above all of these:** the RT/GI preset
patch (roadmap R0a, `docs/roadmap.md:127-190`) — **implemented and verified
this wave** as `LVINUX_RT_PRESET=balanced|performance` (default off;
`scan` alone mutates nothing). `crates/lvinux-loader/src/rt_preset.rs`:
identity-gated at the call site (`build.is_some()`), all 14 documented scalars
verified before one write, compare-then-write, `VirtualProtect` on both page
endpoints, read-back check, BLAKE3 of the 256-byte entry logged before/after —
never the bytes. 8/8 Windows tests under Wine, 7/7 host, sabotage (signature
`0x40` 24→12) turned four tests red. It halves screen probes 4→2 and the GI
budget 24→12 and is the only lever aimed at the 445 ms
`CS_ReconstructRaymarchClassifiedFull` directly. A/B balanced first, on the
594 ms shot, recording d9978 card time and the frame's card time; falsifier:
<10% improvement or unacceptable visuals → R0a dead on this dispatch.

1. Re-baseline on driver 620.85.02 with `/home/sanjxz/vic-static/run-game-g.sh`
   (budget line removed), same scene, same build; then the same run with
   `PROTONPATH` pointed at the 2026-11-29 nightly runner (vkd3d-proton
   `71cae091` instead of `0bb64c56`) — same prefix, one variable. Muted
   isolated KWin session only; never kill the game.
2. A/B the integrated mechanisms one at a time, heavy and light windows
   separately: `LVINUX_PRESENT_PACE=0`, `LVINUX_HW_RT_FREED_GATHERED=0`
   (once ported), `LVINUX_SWEEP_OFF_THREAD=1`, `LVINUX_ASK_FAST=1` (Wine
   semantics first), shader `LVINUX_SHADER_OPT` bits, `LVINUX_STREAM_RETIRE`.
3. Config levers (no code): `LVINUX_PIPELINE_WAIT_MS=16` (ReVIctory `286b574`:
   removes 50 ms+ cruise stutters; our default is 500), then `0`/`24`;
   `LVINUX_CARD_WINDOWS_IDLE_MS=30000` and `LVINUX_CARD_WINDOWS_PERCENT=70`
   (Eikkapine: VRAM 11.7→11.1 GB, no fps change); `LVINUX_WC_KEEP_STORES=1`
   (correctness-sensitive). Already present but off — sixmoon's B+C:
   `LVINUX_STORE_BESIDE=1`, `LVINUX_ASK_FIRST=1`, `LVINUX_ASK_EARLY=2`
   (part of a combined light 23.6→27.2 fps / heavy 17.9→19.9 fps on an RTX
   4070 Ti with the port guard in item 8).
4. FORCE_LOOP A/B on d9978 (heavy window only).
5. R1a A/B (ABBA) once the offline emit probe shows >5% instruction loss.
6. Instrument the ~25 ms outside our lists: relay fetch copy, card-step lists,
   present-list GPU split, DLSS-G work.
7. Gather-order scheduling for d9978 — only after 4–6 report.
8. Port sixmoon's port guard (guards' lock released around `VirtualProtect`,
   per-block claims; sixmoon `watch.rs:2185-2245`) — the one substantial CPU
   mechanism missing here; it edits `watch.rs`, so it goes after the int-hwrt
   lane releases that file.
9. CNF-Larp reference wave (static, 2026-12-05): run A vs B for the code-table
   clamp, read on d9978's card time; run C is the reference profile itself
   (Series S, FHD title res, DLSS quality, FG×2, RT on — the video's exact
   settings), with C2/C3 adding `VKD3D_CONFIG=no_upload_hvv` /
   `no_descriptor_heap`; run D tries `LVINUX_TEXTURE_DETAIL=1..2` for the
   12 GB card. Full matrix in `vic-research/wave-cnf/plan-waveB.md`.
9. `HOST_FLOAT` A/B once ported: pipeline compile ms, volumetric/tiled-lighting
   cards, d9978 ms; one `TRANSLATOR_VERSION` bump groups it with the other
   shader ports (items 10).
10. Shader-lane A/Bs, one at a time, each visual-QA'd: `MASK_PHI_SAME` +
    `EXCHANGE_JOIN` (barrier counts first, then frame), per-site barrier
    modes, xmem legacy-cbuffer-row loads; all share one cache invalidation.
11. longroad tightest-fit allocator: count over-budget seconds and freezes
    before/after; then `BIG_NO_BACK_MB` as an RT-only experiment.
12. Structural CPU lanes after 8: mandy `HEAP_WORKER` (texture pass thread),
    NVIctory fresh-first texture queue, MiniVI interp-live pass.
13. Build flags (Project-VI `.cargo/config.toml:5-8`), applied at a wave
    boundary because they invalidate every object: `-C target-cpu=x86-64-v3`
    for `x86_64-pc-windows-msvc`. Any machine that runs a Series title has
    Zen 2, so AVX2/BMI2/FMA are universal here (host CPU: Ryzen 7 5700X3D);
    our byte loops and mimalloc vectorise for it. Fork also ships PGO; ours
    has none — evaluate `xtask pgo` separately.
14. ~~Upstream slot-eviction family (`5a1c053f` … `7a216250`)~~ — ported
    (2026-12-04, §6; `LVINUX_SLOT_EVICT=1`). Remaining: A/B the sweep's
    submitting-thread ms with the switch on (fork: 57–104 ms per sweep). [F]
15. **Host-lane bundle after this gate:** ~~MiniVI list-thread sharding
    (`5bfc066`)~~ (ported 2026-12-04, §6) and `STATE_CACHE` (`0c7679d`);
    Vesper close-time refresh compaction (`faf3d56`); xmem joined-parts call
    (`294219a`, enhanced-barrier + vkd3d caveat); longroad list-thread cuts
    (`afc97b9`). Each with its own switch and `LVINUX_AB` A/B.
16. **Leila dynamic-slot trio + placed-title rule** (`0002`, `0010`): first
    instrument slot pressure with our 393k defaults, then port the gate, the
    no-lock `wait_for_slots` and the longest-table-copy cache; then
    `placed_is_titles`. Falsifier for the trio: submitting thread does not
    fall by ≥20% at matched draws.
17. **Pixel scaling of d9978** (RT-lit #3): render scale 1.0/0.67/0.5 with
    the dispatch alone. If linear, 0.67 ≈ 198 ms and resolution is the
    ceiling of any native-1440p promise; if flat, the pass is fixed-cost and
    only translation/settings move it. Kill: <20% at 0.5. [T]
18. **PGO** (`xtask pgo`, Project-VI `d3fca43`): train under Proton with the
    fork's termination-safe writer (profile before `TerminateProcess` /
    `process::exit`), then A/B; expected 5–15% on the CPU phase, nothing on
    the card wall. [C]
19. **The flip discriminator — implemented (2026-12-04, `int-flipmarker`).**
    Budget words 5/6 (bytes 20/24) carry, per frame, the largest and total
    post-clamp group counts of compute dispatches, accumulated in **both**
    clamp shaders (`indirect.rs` **and** `indirect/batch.rs` — with the
    default `LVINUX_INDIRECT_BATCH=1` the title's single-record compute
    dispatch is clamped by the batch path, so `indirect.rs` alone would read
    0). `host.rs` reads and zeroes the words beside the mesh notes (card→
    mapped copy widened 16→24 bytes) and prints "compute dispatches: the
    largest group count asked for {n}, {m} groups asked per frame" in the
    5-second line. Three tests green plus hardware twins; sabotage red (host
    zero-loop cut to `0..5`; shader max dropped). Next: two runs to the flip
    and compare the line around the step. Flat → find the constants/inputs
    the shader reads; ~25× → the title enlarges the dispatch and the lever is
    whatever gates that growth. Do this before any further d9978 shader work.

## 11. Graveyard (refuted, with the reason)

- c519 as a shader problem — it was window starvation (bus traffic). [M]
- "GPU nearly idle" — misread of SUBMISSION_US[1]. [M]
- Two-stage relay fetch — already one-in-flight; 0–5% ceiling. [M]
- CUDA/int8 raymatch acceleration — not injectable under Proton; no matmul in
  d9978. [T]
- VRAM pressure as the cause of the 445 ms pass — 445 ms at 639 MiB free vs
  16.68 ms at 4 MiB free. [M]

## Sources

- Run logs (all preserved in `/home/sanjxz/vic-static/logs/`):
  `victory-nvidia-play-20261202-091745-360.log` (run 7),
  `victory-nvidia-play-20261202-082400-480.log` (run 6),
  `victory-nvidia-play-20261202-065153-360.log` (run 3, the prison prologue),
  `victory-nvidia-play-20261201-*` (baseline shots; the 445 ms d9978 line is in
  the 20261201-180547 run).
- PortWatch VI tracker data (2026-12-04 snapshot): `/home/sanjxz/vic-static/tracker.json`.
- Roadmap: `docs/roadmap.md` (working plan, per-run numbers).
- Fork reports: `/home/sanjxz/vic-research/report-*.md` (2026-12-04 wave).
