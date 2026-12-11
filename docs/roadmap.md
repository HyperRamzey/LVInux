# Roadmap: optimisations to implement

Compiled 2026-12-02 from the eight-agent research wave (five repo surveys + three
pipeline analyses) and the `SandBar-developer/LVInux-SandBar` source. Updated as
the remaining reports land (a-sync remainder, a-shader-rt outstanding; the
watchlist new-fork wave is in progress). This is a plan; nothing here is committed
or running.

## Standing goal and wave policy (2026-12-04)

Target: **stable 30+ fps with RT on at native 1440p** (frame generation does not
count toward the number). Work proceeds in waves: (1) agentic sweep of every
live PortWatch build and of upstream, (2) integration and testing, (3) our own
optimisations with logs, debuggers (IDA/x64dbg) and a web-research sweep,
(4) measure and repeat. Up to **32 agents** may run concurrently in this
checkout — the operator raised the cap from 8 on 2026-12-04, and subagents may
spawn their own within the same total. The toolchain moved to `nightly`
(`rust-toolchain.toml` follows the latest nightly automatically; verified
1.102.0-nightly, 2026-12-03) and the workspace moved to the rolling `future`
edition (`cargo-features = ["unstable-editions"]`, nightly-only) with rustfmt
`style_edition = "2027"` — 2027 is not a compiler edition, so `future` is the
staging edition until a release year is cut. `cargo xwin check --locked
-p lvinux-gpu --target x86_64-pc-windows-msvc` passes on this combination
(29.29 s, 9 warnings, no errors; `/home/sanjxz/vic-static/future-edition-check2.log`),
the whole workspace checks clean (31.87 s, 0 errors,
`future-ws-check.log`), and `cargo test -p lvinux-shader --lib --locked` passes
360 tests with 0 failures and 2 ignored (`nightly-shader-tests.log`).
On 2026-12-04 the workspace `rust-version` was raised from `1.89` to `1.95`
(the `fetch_update`→`try_update` migration uses stdlib items stable since
1.95, and clippy's `incompatible_msrv` rejects the old floor on the
Windows-target gate); the shader suite then stood at 366 passed / 0 failed /
2 ignored after the translator wave.
Driver baseline is now **NVIDIA 620.85.02**; every measurement below was taken
on the previous driver and must be re-baselined before it is trusted as a
number. The synthesised catalogue of every lever — with evidence grades, the
fork surveys, the refuted-idea graveyard and the experiment queue — lives in
`docs/optimizations.md`.

**Upstream is Darner.** `trustno1-coder/VIctory-NVIDIA` is stale (DMCA'd per
press reports); the live continuation is `tyr0nsur/Darner` — VIctory-NVIDIA
renamed, GPL-3.0, HEAD `e3dc83a1` = `v2026.12.03.02-47`, ~3 tags ahead and ~100
files absent here. Its history was squashed/rebased at the 2026-12-01 mirror
snapshot, so there is **no merge base** and integration is file-level porting.
It is fetched into this checkout as `refs/darner/main`; the ranked port list is
`docs/optimizations.md` §4 and `/home/sanjxz/vic-research/darner-diff.md`.
Wave 1 in flight (2026-12-04): `readable_len` page probe + RT page gather
(`6dbe5dd`, `7a9d3fd`), `PRESENT_PACE`, the policy-gate fixture (`42962728`),
the shader-optimizer passes, LowStutter's texture hash/cold start,
dynamic-slot batch release and procmem opt-in, and MiniVI's descriptor WC
metadata shadows. Wave 2: `ASK_FAST`/`SUBMIT_PIPE`, `SWEEP_OFF_THREAD`,
split-send mode 2, texture/heap ordering, `STREAM_RETIRE`; then `HOST_FLOAT`,
uniform-mask joins and per-site barrier modes (one translator bump), the
sixmoon port guard, longroad's tightest-fit allocator, and the structural CPU
lanes (mandy `HEAP_WORKER`, NVIctory fresh-first texture queue).

## Hardware-RT artefact wave and wave-3 integration (2026-12-07, live runs)

The title runs with full hardware RT. Giant triangle slivers appear in play —
clusters fixed in world position, blinking at the BLAS rebuild cadence (~30
builds/s measured). Runs #2/#3 (Series S 720p source, DLSS preset L, balanced to
1440p, RT on, no FG; driver 620.85.02): baseline 59–69 ms/frame (15–17 fps);
the artefacts persist with `LVINUX_HW_RT_TLAS_FRESH=1`, `LVINUX_HW_RT_REFIT_BUILT=1`
and `LVINUX_HW_RT_SOFT_READS=1`. Run #3 with `LVINUX_HW_RT_LIFT=0` (every
traversal loop unlifted, every ray misses) showed no crisp sliver across 8+
sampled frames over ~3.5 minutes while builds and refits continued (refit
469,998, refit→rebuild 2,065): the slivers are produced by ray hits — corrupt
acceleration-structure content or how hit data is consumed — not by the raster
path or the build machinery's side effects.

Ranked causes (ana-hwrt-artefact, file:line in that report): (1)
translation-time CPU reads of GPU-written quant24 vertex and meshlet index data —
the only formats decoded straight from title memory (plain VBs, plain IBs,
transforms and TLAS instance descriptors all use shadows refreshed at submit);
queued submissions may still be unrun at the read; (2) `validated_ibs` widening
from a translation-time `max_index` hint (previously uncounted); (3)
`cached_meshlet_ib` VA-key reuse across rewritten buffers. Excluded by
measurement: refit-from-unsubmitted-source (guarded by REFIT_BUILT, refusals
observed), TLAS buffer aliasing (guarded by TLAS_FRESH), the soft-read reader
(`read_title` is a CPU safecopy in both modes), no-lift programs (forced misses,
0.0 such dispatches/frame), budget deferral (masked instances 0).

Implemented this wave (each default preserves old behaviour; every lane green
with a red-under-sabotage proof and `cargo xwin clippy --all-targets … -D
warnings` exit 0):

| lever | switch (default) | evidence |
|---|---|---|
| Drain submitted work before a translation-time decode (diagnostic discriminator for cause 1) | `LVINUX_HW_RT_DRAIN` (off) | hwrt.rs:241/305/4547; lock-safety argument in the doc (no manager lock held; THIN self-drain is a no-op via `queue::no_drain_here`); sabotage red on the switch predicate |
| quant24 VB and meshlet IB bytes decoded as the list is **submitted** (`LateFill` in `plane_upload`'s `Step::Plane`), not at translation | `LVINUX_HW_RT_LATE_READ` (off) | hwrt.rs:262/1854/3906; carve-outs named: plain-IB `max_index` widening skipped (answer is baked into VertexCount and the recorded clamp), `cached_meshlet_ib` bypassed (address-only key cannot tell a rewritten buffer); sabotage 2 (`written = 0`) red "the fill gives the decode's bytes, byte for byte"; sabotage 3 (`reads_title_content` → false) red "quant24 vertices"; md5 5e522811… before/after restore |
| Every BLAS build gets a buffer of its own (mirror of TLAS_FRESH) | `LVINUX_HW_RT_BLAS_FRESH` (off) | hwrt.rs:133/147/3214; refit source cloned before the fresh destination is inserted (source≠dest is legal for PERFORM_UPDATE); sabotage (`reuse_in_place` → true) red `left [0], right [0, 1]` |
| Decoded-geometry extents in the periodic report: widest AABB per axis, max abs position, each with the console VB VA; top-3 since start | `LVINUX_HW_RT_EDGE` (on; tracking always on) | hwrt.rs:1121-1168/2425-2473/2586-2612; extrema accumulated per decoded vertex in both read paths; sabotage (empty `Extrema::add`) red 0.0 vs 4.0 |
| Always-on counters for causes 2 and 3 | none | SANITY[6] "index buffers widened by the translation-time hint" (hwrt.rs:4761/2861); STATS[17] "meshlet IB cache dropped" (hwrt.rs:5834/2844) |
| Bounded heap-worker mailbox (8 due heaps, oldest dropped and counted once per power of two), promotion refuses without a tripwire, `arm_with` refuses unaligned/uncoverable specs | none | heap_worker.rs:250-296; shadow/gpu_only.rs:551-572/952-975; three sabotages red→green with hashes |
| Review nits: per-thread draw pass budget (`FRAME`/`SPENT` thread-local; worker unbounded by budget), pure `forced_pressure_from`, deterministic freed-address tests (decommit inside a held reservation), AVX2 tests early-return, lock-free `dynamic_handle` for slots the list just took, behavioural texback `DEFAULT_KINDS` test | none / `LVINUX_HEAP_WORKER` test now pure | draw.rs:8430-8444/4292-4305; residency.rs:519-521; watch.rs:5146/5148-5152; shadow.rs:2370/2457; descriptor/host.rs:6015-6041; texback.rs:769-786 |

Gates: release build `cargo xwin build --release -p lvinux --locked --target
x86_64-pc-windows-msvc` exit 0 in 3m33s (2026-12-07 02:18, exe 17,530,368 B at
`target/x86_64-pc-windows-msvc/release/lvinux.exe`, all four new switch strings
present); per-lane Windows test runs under Wine green (late-read focused filter
13 passed; the two HLSL-compile environment failures — `SANITIZE_HLSL`,
`REMAP_HLSL` under wine — are pre-existing). `docs/env-options.md` has rows for
every switch above.

Run plan (next): #4 `LVINUX_HW_RT_LATE_READ=1` with the same scene. `play` sets
`LVINUX_THIN=1`, and under THIN the lane thread that translates a list is in the
submission line itself, so DRAIN's self-drain is a documented no-op there — the
DRAIN arm needs `LVINUX_THIN=0` and is a separate run, not the first. DRAIN is
also the only arm that can separate cause 1 from causes 2/3 cleanly, because
LATE_READ's own carve-outs (plain-IB widening skipped, meshlet cache bypassed)
remove those two at the same time; if #4 removes the slivers, a DRAIN arm with
THIN=0 decides whether ordering alone was the cause. d9978's share is captured
in the same runs with `LVINUX_CARD_TIME=1 LVINUX_CARD_TIME_EVERY=4
LVINUX_CARD_METER_PIPELINES=1`. Then the perf ABBA campaign (one switch per run,
fresh cache): `LVINUX_QUARTET_REORDER=1` (bit-exact reorder),
`LVINUX_HOST_FLOAT=1`, `LVINUX_FAST_MATH=1`, `LVINUX_JOIN_EDGES=1` /
`LVINUX_LOOP_EXIT=1` (both in this tree with golden tests pinning default-off
translation), and `LVINUX_RT_PRESET=balanced` only after the others are
attributed.

Results: pending the game run; this section is updated with measured numbers at
the wave gate.

### Run #4 and the driver wedge (2026-12-07 03:08–06:11 MSK)

The run plan above was executed as run #4: started 02:54:47 MSK (same recipe,
`LVINUX_HW_RT_LATE_READ=1` the only functional delta vs run #2; the switch
line and the startup line "hwrt: quant24 vertex and meshlet index bytes are
decoded as the list is submitted … on=true" both confirm it; `LVINUX_CARD_
METER_PIPELINES=1` added for the d9978 share, `TLAS_FRESH`/`REFIT_BUILT`/
`SOFT_READS` as in #2). Scene up 03:06:49, intro interior 11.5 fps / 86.8 ms
/ 4197 draws; LATE_READ worked across ~1 minute of heavy churn — BLAS live
3208 (built 4189, refit 6678, refit→rebuild 459, rehydrated 2004), TLAS
builds 860, TLAS asked 13,302/73, quant24 VB 8,222 / meshlet IB 43,063
decoded (289 MB), AS memory 361 MB, and both carve-out counters read 0
(index buffers widened by the translation-time hint 0; meshlet IB cache
dropped 0), as designed. EDGE extents were world-scale and sane (widest
2.4e3 units, max |pos| 1.2e3, first at vb 0x5b2b10080) — no corrupted
decode visible before the freeze. The open world was never reached, so
there is no sliver verdict from #4.

Then the driver wedged. Last card-time line 00:07:50Z, last log line
00:09:08Z; the game's main thread sat in `ntsync_schedule` waiting on a
fence with no D-state thread of its own, 2 threads running. Kernel journal
(`target/run4-wedge-journal-k.log`, 03:00–03:25 MSK):

- 03:08:15–03:08:44 — 18 × `NVRM: intermapRegisterDmaMapping: Failed to
  insert new mapping node for range …` (64, 448, 256, 192, 256 and 1,344 KiB
  ranges in the 0xDDF59../0xDEA2C../0xDE342.. GPU VA windows), 17 ×
  `gpu_vaspace.c:4155` and 17 × `gpu_vaspace.c:1846` asserts on GPU0. The
  first fault window matches the world-load upload burst.
- 03:10:28 — kwin_wayland and nvidia-modeset enter D; first hung-task
  report 03:12:30 ("blocked for more than 122 s").
- The lockup detector names the RM rw-semaphore's **writer**:
  `lvinux-list-7:154100` (tgid 130556 = the game), state **R** (spinning),
  stack `serverInterUnmapInternal → serverInterUnmapMapping →
  rmclientInterUnmap_IMPL → dmaUpdateVASpace_GF100 → virtmemUnmapFrom_IMPL
  → intermapDelDmaMapping → btreeUnlink`. So the deadlock originates in
  our run's intermap unmap path, in kernel, holding the RM write lock;
  kwin (reader) and a co-tenant CUDA test (writer) blocked behind it. The
  03:14:33 report also names `ntt::tests::gpu:209659` (a peer session's
  CUDA test, project g6me) as blocked — a victim of the same lock, not the
  holder, though its mappings added VA pressure.
- 03:16:36 — SIGTERM'd the run tree (alt+F4 was delivered but never
  serviced by the frozen main thread; `RUN_EXIT=241`); the driver's own
  resource teardown also spun (`serverFreeResourceTree` /
  `portSyncSpinlockAcquire`), then "Future hung task reports are
  suppressed". nvidia-smi and a fresh vulkaninfo both hung; only a reboot
  (~06:11) cleared it. A peer CUDA co-tenant (g6me-a7) has been given the
  evidence and a serialize-before-you-start protocol; a game run and their
  CUDA suites must not share this GPU again.

Attribution, stated narrowly: the holder of the deadlocked RM lock is our
list thread, and the first fault is the driver's internal mapping-btree
insert failure under a small-mapping burst. That insert failure is a
driver-side bug (`gpu_vaspace.c` asserts, no Xid, unrecoverable RM
spinlock), but whether LATE_READ's per-batch reservations are what pushed
the mapping count over the edge is unproven: #4 differs from the working
full-RT baseline (#2) only in LATE_READ, yet the trigger coincided with the
world-load burst and a co-tenant CUDA client. Two read-only lanes are
checking the code while the box is free of GPU work: `ana-late-read-va`
(allocation/lifetime profile of the late-read reservation path — does it
create fresh VA mappings per batch or reuse a pool, and can it grow
unbounded) and `ana-late-read-bounds` (can any carve-out — skipped plain-IB
widening with the baked VertexCount, meshlet `(n/3)*3`, bypassed
`cached_meshlet_ib`, a short fill — feed a malformed or out-of-range build
input). Decision gate before the next run: if either lane finds a real
hazard, harden it first; otherwise re-run the same configuration with the
GPU exclusively ours (no CUDA co-tenant) to decide whether #4 reproduces
alone.

Analysis result (both lanes complete, read-only, HEAD `107bf9de`):

- **`ana-late-read-va` — LATE_READ adds no GPU mappings.** A reservation is
  `Vec<u8>` growth only (`reserve_stage`, hwrt.rs:1956-1961: `align_stage`
  + `resize`; no resource, no map, no VA). The flush cadence is identical
  to the pre-wave tree (≥16 MiB stage per call, `chunks()` ≤64 builds /
  16 MiB, hwrt.rs:2192-2207/4447; pre-wave 697ab0a1:3577), and on this
  54.8 GiB host the block pool is on (`small_host_ram()` false;
  residency.rs:298-301), so every ≤4 MiB chunk (`BUFFER_MOST`,
  pool.rs:1493) is a `CreatePlacedResource` piece inside a reused 64 MiB
  heap (pool.rs:1524-1612) — no per-chunk mapping. Only >4 MiB chunks reach
  `upload_buffer_own` (committed UPLOAD + Map, host.rs:16405-16466), and
  run #4's average decode is 5.9 KB, 0.42 MB/frame staged. At a world-load
  burst LATE_READ *removes* the pre-wave per-unique-meshlet committed
  uploads (697ab0a1:3748-3751; ~10² committed mappings, 256-byte rounded,
  persistent until title memory frees) and keeps ~4 stage chunk requests
  per frame; run #4 aggregate was 6 upload blocks (384 MB) and 14 staging
  blocks (896 MB) — roughly an order of magnitude fewer distinct mappings
  than the old path. Nothing grows per frame; SPARE is byte-capped;
  pieces rest back into blocks. Ranked cause of the 03:08:15
  `intermapRegisterDmaMapping` insert failure (same two ranges retried
  at :15/:17/:43): driver VA-space btree insertion failure under the
  concurrent mapping burst — **high**; CUDA co-tenant — medium-high (it
  was a victim of the RM lock, but a co-mapper); the title's own
  world-load host burst (9,993 MB texture queue, 896 MB staging, 384 MB
  upload, 361 MB AS) — medium, present in the run #2 baseline too;
  LATE_READ — **low**. Settling measurement: exclusive-GPU A/B
  `LATE_READ=0` vs `=1`, same scene, with `plane_upload` call/byte
  histogram, committed-allocation counts, `pool::blocks_mb()[3]`,
  `MADE`/`LET_GO`, fresh-driver dmesg.
- **`ana-late-read-bounds` — no fault path from the three carve-outs.**
  (a) the plain build's indices are never the title's buffer:
  `clamp_ib` is recorded unconditionally (hwrt.rs:4781-4793) and rewrites
  every corner ≥ `eff_vc` to `0,0,0` at execution from the shadow's
  execute-time contents (SANITIZE_HLSL 1390-1393; the UAV barrier at
  3928-3935 orders it before the build wave), and all backing ranges are
  sized from the same baked count as the descriptor (quant24
  `vcount*12`/stride 12; plain index `tris*12` vs `tris*3` R32; meshlet
  `(n/3)*6` vs `(n/3)*3` R16) — exact, so a carve-out can misrender
  (silent degeneracy; the SANITY[3] warn is unreachable under LATE_READ
  because `scanned_max` is None) but not fetch out of range. (b) the
  cache is bypassed entirely under LATE_READ (branch 4643-4655 precedes
  both cache paths; the structural `index_count` is used), and its key
  includes `icount`/`vertex_count`/`flip` — content-blind, not
  count-blind; no stale count/size can reach the build. (c) `(n/3)*3`
  drops only the partial primitive; reservation and descriptor are both
  derived from `n/3` (python-verified), the decoder works in triangles,
  and the GPU sees a flat R16 buffer — no stride/secondary count to
  desynchronise. Short fills leave defined zeros and can never leave the
  descriptor expecting real contents beyond the reservation.
- **The real late-read hazard is adjacent, not a carve-out:** the title's
  structural `u32` counts reach the reservations unchecked. `vcount =
  u32::MAX` asked `stage.resize` for 51.5 GB via the infallible allocator
  path (abort on failure; the old `read_title` does `try_reserve_exact`
  + page probes and returns None, hwrt.rs:784-795), and
  `stage_meshlet_late` lacked the plain branch's `SANITIZE_MOST` cap
  (4,194,240; checks now at 4800/4823). **Hardening landed**
  (`impl-late-read-caps`, 2026-12-07 ~07:22Z, hwrt.rs +61/−3): fallible
  `reserve_stage` (`try_reserve` at :1961), `SANITIZE_MOST` count caps in
  both `stage_*_late` (:1976 quant24 `vcount`, :2007 meshlet `icount/3`;
  refusal → geometry inactive in its place, the existing `?` contract at
  :4576/:4668), and two tests pinning the cap and the fallible reservation
  (:6662/:6688). Measured: clippy `-p lvinux-gpu --all-targets -D warnings`
  EXIT=0 (24.75 s on the tested content, `lane-late-read-hard-clippy2.log`),
  focused Wine run 2 passed + 1 passed, WINE_EXIT=0
  (`lane-late-read-hard-final-green1/2.log`), and each guard reverted
  alone went red — quant24 cap removed: `one vertex past the cap`,
  FAILED, WINE_EXIT=101; meshlet cap removed: `one triangle past the cap`,
  FAILED, 101; `try_reserve` removed: `memory allocation of
  9223372036854775807 bytes … failed`, WINE_EXIT=9. The quant24 comments
  name the sanitising plain path as the cap's source: the quant24 decoder
  itself is bounded by title-VA readability (`read_title`), not by
  `SANITIZE_MOST`. A tighter byte cap (4 MiB/1 MiB, `BUFFER_MOST` order)
  was proposed by the va lane but would refuse counts the plain path
  accepts; the count cap keeps the two paths' contract identical.
  Residual: the cap still permits `SANITIZE_MOST` counts (~50 MB quant24 /
  ~25 MB meshlet per geometry, the plain path's existing bound), and a
  failed `try_reserve` after `align_stage` leaves ≤15 zero padding bytes,
  discarded with the batch.

### Run #5 — LATE_READ re-run on an exclusive GPU (2026-12-07 07:49–08:07 MSK)

Run #4's exact switch set re-run with the GPU exclusively ours (`g6me-a7` idle,
window announced; `LATE_READ=1`, `TLAS_FRESH=1`, `REFIT_BUILT=1`,
`SOFT_READS=1`, `CARD_TIME=1 CARD_TIME_EVERY=4 CARD_METER_PIPELINES=1`,
`DLSS_PRESET=l`, `LOG_SYNC=1`, `SUBMIT_SPLIT=1`, `RELAY=2 RELAY_COPY=1`) plus
`--preload`. Build sha256 `6a222dcb…` (the late-read-hardened one).

- **Preload** (SCSKiller-style whole-library warm, as asked): 07:49:14–07:58:25
  — **9.2 min** at ~950 % CPU, 27 threads, RSS 5.6 GB; its own lines go to
  the start's window (play removes `LVINUX_LOG_FILE` for the child), only
  "Shaders preloaded …" on success. Whole-library warm is far too slow for
  A/B turns; per-pipeline blobs (P1 upstream item) stay the fix.
- **Scene up** 07:58:25. Intro interior: caption 15.5 fps / 64.6 ms / ~4,500
  draws; frame times median 67.0 ms, p95 81.1, p99 83.0, 16/16 over 50 ms.
  Card meter (read a second after the frames): 39.2–43.4 ms/frame in the
  title's 198–215 lists and our present copies, 2.0–2.8 ms in 9–11 of our
  lists. `d9978` did not appear in the sampled by-pipeline rows in this
  interior scene (no match for its hash in the log).
- **Artefacts:** the sliver class is **still present** with `LATE_READ=1`
  (operator observation during the run). The three ranked causes the wave
  addresses — translation-time quant24/meshlet reads, `validated_ibs`
  widening, `cached_meshlet_ib` reuse — are therefore not sufficient on
  their own, or LATE_READ does not remove cause 1 completely. Next ranked
  causes are the two ReTerry/SandBar fixes absent from this tree
  (`/home/sanjxz/vic-research/upstreams/rvictory-report.md` §B1/B2):
  meshlet-decode revalidation + refit topology stamp, and unreadable
  transform → inactive geometry (today identity, i.e. triangles at the
  BLAS origin — "fixed in world place"). Lanes `impl-rt-sandbar` (B1+B2,
  with revalidation-refused and refit-refused counters) and
  `impl-tlas-marked` (B3) are running.
- **hwrt inputs** (05:06:46Z): index buffers clamped on the card 172,839;
  vertex buffers sanitised 1,215,910; geometries given inactive 0; indices
  past their vertex count 0; widened by the hint 0; build memory pieces 221
  (322 MB), spare 230 MB; BLAS inputs read by copies 1,072,821, in place 0.
  The first two counters are per-geometry-per-build cost, not corruption.
- **Driver: no wedge, but the same fault family fired with no co-tenant.**
  Clean close via alt+F4 at 08:07:09, `EXIT=0`, nvidia-smi 0 %/523 MiB.
  Yet `journalctl -k` shows `intermapRegisterDmaMapping: Failed to insert
  new mapping node` from 08:01:24 to 08:01:32 for three ranges
  (`0xDDF2AF0000`, `0xDDF1200000`, `0xDDEF080000`; tens of repeats each),
  then **243 × `gpu_vaspace.c:4155/1846` asserts** by 08:01:58. It did not
  escalate. Attribution update: the CUDA co-tenant is an **amplifier**, not
  the trigger — the trigger is our own host-mapping burst during the
  world-load/over-budget period (same window: "the card's own 10000 MB in
  use of a budget of 8017 MB", 05:01:20Z). Direction: cut mapping churn and
  VRAM pressure (POOL_TIGHT A/B — 1.5 GB and 192 MB vs 2,178 MB evictions
  measured upstream — and the 64 KiB send floor), and treat every run as
  wedge-capable regardless of co-tenants.

### Run #6 — SandBar ports on the same recipe (2026-12-07 09:58–10:28 MSK)

Built `6dd27584287a009a…` (17,541,120 B, 3 m 33 s) from HEAD `107bf9de` + the wave tree:
late-read hardening, ReTerry's B1 (meshlet-decode revalidation + refit topology stamp) and
B2 (unreadable transform → inactive), the `tlas_marked` bitset, and `docs/env-options.md`
rows for both new switches. Recipe identical to run #5 plus
`LVINUX_HW_RT_MESHLET_CHECK=1` and `LVINUX_HW_RT_TX_MISSING_OUT=1` (both default-on anyway).

**Timeline.** Launch 09:58:47; ~9.5 min of preload, then the boot splash sat waiting for
input until the first Return at 10:23:34 (15 min lost — the splash does wait), intro
interior up 10:24:30 at 13.8–16 fps / 63–79 ms / ~4,440 draws (run #5 baseline: 15.5 fps /
64.6 ms / ~4,500). At 10:28:47 the 1,800 s `timeout` sent SIGTERM (EXIT=124) — ~4.3 min of
world observed. No wedge afterwards: GPU 0 % / 508 MiB, nvidia-smi responsive.

**Verdict — the artefact class persists.** Operator-confirmed on screen at 10:28
("artefacts are still clearly there", window-view frame): same speckled/ragged sliver
class. The new mechanisms **never fired in the whole log**:

- `meshlet cache trusted/same 0/0`, `meshlet IB revalidations refused 0` — the cached
  meshlet-decode path is not used by this scene at all;
- `refits refused for changed topology 0` — no refit was downgraded by the new stamp;
- `transforms unreadable (geometry given inactive) 0` — B2's arm was never taken;
- while the older sanitising stays busy: `index buffers clamped 7,474`,
  `vertex buffers sanitised 59,009`; build memory 279 pieces / 393 MB, spare 213 MB.

So B1 and B2 are **refuted as sufficient causes** for this scene, and B1 cannot even be
exercised there (no meshlet decodes). The slivers come from the plain/quant24 geometry
path, whose translation-time title reads are still unsynchronised. Next cheapest test:
`LVINUX_HW_RT_DRAIN=1` (wait for the title's earlier submissions before the decode;
implemented at `hwrt.rs:241`, off by default, no rebuild needed). Both SandBar switches
stay default-on (inert where their paths are unused); the posture is revisited at the wave
gate.

The driver fault family fired again during play (intermap/gpu_vaspace asserts at
~10:28:14, 797 cumulative since boot), no wedge — consistent with the mapping-churn census
(`target/mapping-churn-plan.md`: `TLAS_FRESH=1` alone is 30,849 fresh 4 MiB buffers per
run).

**Window lesson.** 1,800 s is too tight when the splash waits for input: budget ≥ 2,700 s
and press Return the moment the splash appears (saves ~15 min).

### Run #7 / #7b / #7c — the DRAIN discriminator and the driver death (2026-12-07 11:12–11:48 MSK)

No rebuild: `LVINUX_HW_RT_DRAIN` is in the pinned `6dd27584…` binary. Three attempts:

- **#7, DRAIN on the run #6 recipe** (11:12–11:20, `target/run7-drain.log`, closed cleanly
  by alt+F4 at 11:20:36, EXIT=0). Non-discriminating by construction: the recipe leaves
  `LVINUX_THIN=1`, and `drain_submitted_work` (`hwrt.rs:302-304`) does nothing when the
  lane thread translates the lists. Scene at 11:16:10 (an early Return saved the launch's
  15 minutes), 8.2 fps / 108–142 ms; the artefact class was visible in the window view.
- **#7b, `LVINUX_THIN=0` + `DRAIN=1`** (11:22–11:31, `target/run7b-thin0-drain.log`; the
  session teardown killed it, no EXIT). The drain logged on=true at 11:23:14
  (`a translation-time decode waits for the submissions before it`); scene at 11:23:25,
  ~10 fps / 92–97 ms. **Operator verdict: "way less artefacts and way less frequent, maybe
  once in 10–60 seconds, but it's still there."** The translation-time read race is thus
  involved but not sufficient on its own.
- **#7c control, `THIN=0` + `DRAIN=0`** (11:41–11:48, `target/run7c-thin0-nodrain.log`;
  scene at 11:47:14 at 13.3 fps / 75 ms) — launched to separate the THIN=0 change from the
  drain. At **11:48:27 the NVIDIA driver died**: `intermapRegisterDmaMapping: Failed to
  insert new mapping node` for several ranges, then a kernel BUG at `btreeUnlink+0x397` in
  the NVRM unmap ioctl path; the last memory line had the card's own 9,743 MB in use of a
  7,760 MB budget (PC-shared 9,840 MB). The operator rebooted at ~11:56. No control
  observation was recorded.

The crash is the mapping-churn family turning fatal (`target/mapping-churn-plan.md`), now
with a kernel trace to anchor it. The attribution question (`DRAIN` vs `THIN=0` vs both)
stays open. Next GPU experiment after g6me's full slate (they hold the card; their runs stay
near 0.5 GB): repeat the pair `THIN=0 ± DRAIN` on the fresh boot. If the drain is the
effective change, the residual 1/10–60 s instances point at reads the drain does not
cover — most plausibly a transform read for a geometry with no quant24/meshlet/plain index
buffer, which `reads_title_content` (`hwrt.rs:284`) skips today. Static work only until the
card returns.

## Static lanes with the card held (2026-12-07 afternoon MSK, no runs)

After the 11:48 driver death the card went to a peer session for its full GPU slate
(`g6me`), so this window is static-only: no game runs, no Wine test executions. The
window's lanes, and what landed:

- **recordprio** — `LVINUX_RECORD_PRIORITY` (`kernel.rs:856`, default off): the title's
  recording threads, those it places with `SetThreadGroupAffinity` on console processors
  8–12 (mask `0x1f00` exactly), are raised to `above` (Win32 1) or `highest` (2) and held
  against the title's later `SetThreadPriority` asks; any other value is off with one
  warning. Five tests green under Wine before the handover; the probe showed the raise
  reaches the scheduler — nice −1 (`above`) / −3 (`highest`) on the `0x1f00` thread only,
  control arms 0 (`/proc/<pid>/task/<tid>/stat` field 19, not the Wine API's own answer).
  Sabotages (mask widened; default raised) both red, reverted. In-game A/B/B/A deferred.
- **cpubatch** — `LVINUX_AVX2_DIFF` (`shadow.rs:4145`): AVX2 `changed_runs` (larp parity
  test over lengths 0..=64 all-equal/all-differ/alternating, one-byte moves, unequal
  lengths, 64-case fuzz), scalar path unchanged and the only path when off.
  `LVINUX_MEMORY_RANGES` (`watch.rs:321`): lock-free `RangeSet<32>` for the owned-page
  asks (slots plus overflow behind a seqlock; `own`/`disown` write both stores). Both
  default off; clippy both arms and Wine tests green; sabotages B/C1/C2/C3 red, reverted.
  The release microbench landed (`target/impl-cpubatch-report.md` §Microbench; Wine replica
  of the same primitives, so magnitudes are Wine's SRWLOCK and the direction is
  architectural): AVX2 4.44× scalar on 64 KiB dirty-page windows, 2.82× on all-equal pages
  where the scalar 512-byte compare exists; the switch dispatch is below the 0.1 µs
  resolution. The vector arm was verified executing under Wine (the feature-detect branch
  took the AVX2 path on every call), and both benches hard-code a 64 KiB window
  (`shadow.rs:5460`, `:5491`), so the table varies workload content, not size. At the live
  19–22 ranges `RangeSet::contains` is 10–11% cheaper
  single-threaded (14.1–15.0 → 12.5–13.5 ns/ask) and 14–16× cheaper aggregate under eight
  concurrent askers, where the plain path's shared read lock serialises; `snapshot` is
  16–24% slower, but the production mix (`writes()`) takes one snapshot per asking and then
  asks `owned()` per page, so the set still wins. Both stay default off pending an in-game
  A/B; default-on is the documented candidate.
- **heavy-e1** — E1 "zero-edit" for the heavy-frame flip (the discriminator in
  `docs/optimizations.md:63-88`; its group-count half is already in `COMPUTE_GROUPS`): a
  kind-2 indirect dispatch counter (`indirect.rs:57-86`, incremented at `draw.rs:7413` on
  the execution path, taken beside the group counts in the `indirect mesh dispatches:`
  line, `host.rs:17667`). At the flip, grep `compute dispatches`: a flat count with the
  ~25× group jump means the same dispatch was enlarged; both jumping means more
  dispatches as well; flat in both sends the question to E2. Test
  `only_compute_dispatches_move_the_frame_count` added (`indirect.rs:2931`). Lead re-gate
  on the merged tree: clippy `--all-targets` and `--all-features` both EXIT=0
  (`target/lead-clippy-gpu-after-e1.log`, `target/lead-clippy-gpu-af-after-e1.log`). Its
  focused green run and sabotage red are **deferred** — the crate has no native build
  (246 errors), so the only executable form is the Windows test binary under Wine,
  forbidden this window; open gap, first item of the next device window. The lane has
  since taken **E2** (`LVINUX_CONST_HASH`, default off): a 64-bit FNV-1a hash of each
  bound root constant-buffer view's bytes at a kind-2 execution, logged once per change
  per (pipeline short hash, slot) through `watch::materialize` + `host::read_into`, with
  miss counts instead of faults — the constants half of the flip discriminator
  (`target/heavy-state-forensics.md:295-301`); same deferred-execution rule. E2 is
  code-complete: the probe is `draw.rs:163-262` (FNV-1a, per-list on-change state), the
  method `:7186`, the call inside the `kind == 2` success branch `:7601`, logging
  `const probe: pipeline {short} slot {n} {hash:016x} of {n} bytes max {max}` for the
  first 256 bytes of each declared root CBV, misses told once per (pipeline, slot), no
  readback. Its tests and sabotage compile; the red run is deferred with E1's. After the
  owners repaired two in-flight breaks (as pool's `hwrt.rs:3159` E0382; the heap lane's
  dead `shadow::covering`), the lead re-ran the merged gates: clippy `--all-targets` and
  `--all-features` both EXIT=0 (`target/lead-clippy-g1-e2.log`,
  `target/lead-clippy-af-e2.log`). Next run: `LVINUX_CONST_HASH=1`, then
  `grep -n 'const probe\|indirect mesh dispatches\|frame times'` — a d9978 line at the
  jump means its constants changed; no line with a flat dispatch count sends the probe
  deeper; `unreadable (...)` means the CBVs are GPU-heap-only and a readback is needed.
- **heap1** — heap-feed stage 1 (announcer + verifier, `LVINUX_HEAP_CHECK`, no transport;
  `callhook.rs` RIP-relative callhook relocation): implemented and accepted. The 17-detour
  announcer installs from `run.rs` only when `execute && known build && check_on()`; the
  verifier model/compare/read tracking lives in `heapfeed.rs` with six pure tests; the
  heap-events table (`lvinux-game/src/hooks.rs`) carries only per-build RVA/entry bytes
  (policy green, 486 files). The crate has no native build, so the lane ran the real
  module natively in a `#[path]` selftest host (`target/heap1-selftest`, only the two
  non-test-called readers stubbed): 6/6 green (`selftest.log`), and three perturbations
  turn named tests red — announcements cut (`sabotage-ii.log`, 4 red), one event kind
  dropped (`-iii.log`, 1 red), switch forced on (`-iv.log`, 1 red). Both clippy arms
  fresh EXIT=0 (`target/heap1-logs/gpu-clippy-{default,all-features}-fresh.log`). The
  in-tree Wine run and the run-time "0 differing bytes over ≥3 frames" proof are
  deferred with E1/E2. Stage 2 (transport behind `LVINUX_HEAP_FEED`, default off, per
  `target/heap-feed-plan.md` §4 row 2/§3.4, darner `host/heapfeed.rs:46-208` shape) is
  under way; `hwrt.rs` stays with aspool.
- **cpubatch, counters** — the measurement side of the mapping-churn plan
  (`target/mapping-churn-plan.md` §5), implemented: a periodic residency census behind
  `LVINUX_RESIDENCY_EVERY=N` (whole seconds, read once; the periodic line repeats the
  placement message with a prefix and is inert when unset; the final line is
  byte-identical), free MB and empty-block count split texture/staging/upload appended to
  the `LVINUX_POOL_STATS=1` line with every old field unchanged, and `over budget by
  X MB` on the `memory now:` line from the same `video_memory()` tuple. Five pure tests
  and five sabotage reds at named assertions (S1-S5), final green run after revert;
  clippy both arms, test build and policy (`487 files ok`) green. The lane ran its
  filtered pure tests under Wine as a CPU-only runner — no adapter, no D3D object, no
  title, 1,386 tests filtered out; the device-touching test binaries remain forbidden
  this window. `hwrt.rs` untouched by the lane.
- **aspool** — rank-1 of the mapping-churn cut plan (`target/mapping-churn-plan.md` §3 and
  §5.1), implemented in `hwrt.rs` only: a retire-time AS buffer pool behind
  `LVINUX_AS_POOL=1` (default off), TLAS only. A buffer enters the pool at the `Drop`
  that the retire queue runs past the fence + `bury_lag` (the exact moment the old code
  freed it), and `alloc_or_reuse_as` takes the smallest buffer of the kind at least the
  need before `create_default_buffer`; size-bucketed, 128 MiB cap, 16 per bucket, oldest
  let go first, drains at/over the headroom-reduced budget. BLAS is refused at both ends.
  One deviation from the plan, argued in the report: each pooled buffer carries its last
  build's `Arc<BlasRefs>`, because a descriptor slot rewritten in place may be read
  before the new build runs and a reused top level must name only live BLAS buffers.
  Counters are the `; AS pool:` suffix on the `hardware RT inputs` line (made/reused/
  kept/let go/holding/queued), empty with the switch off. Five pure tests and seven
  compiled-then-reverted sabotages (A-G, each with its named assertion); red runs and
  Wine test execution deferred with E1/E2. The lead verified the sites, the empty
  `SABOTAGE` grep and the three final gate logs. Targets the family that killed the
  driver at 11:48 (30,849 fresh 4 MiB buffers = 120.5 GiB create/delete in run #5).
- **aspool, lease trim** — mapping-churn rank 2(a) and §5.6, done in `hwrt.rs` only:
  `LEASE_TRIM` = 32 MiB when `used > budget` (256 MiB otherwise, read through
  `host_made().video_memory()` before the lease lock — no lock-order cycle;
  `Host::video_memory` takes no manager lock), enforced at each give by evicting the
  oldest spares (`LeasePool::give` returns the pieces to free, `Lease::drop` retires
  them); readback spares stay at the full cap. The `hardware RT inputs` line gains
  `trimmed {n} ({n} let go), spare buckets {…}` after the unchanged `spare MB` field.
  Three new pure tests + the updated lease test, three compiled-then-reverted
  sabotages with named assertions; gates green (plain 8.87 s, all-features 13.37 s,
  test build 14.47 s, policy 487 files); red runs deferred with E1/E2. §5.2 and §5.4
  landed in the same file: `Ledger::note_freed` counts every AS buffer freed past its
  fence by kind (`freed_n`/`freed_bytes`; the old `freed` BLAS total is unchanged) and
  the periodic `hardware RT BLAS memory:` line gains `freed past their fence by kind
  BLAS {n} ({mb} MB), TLAS {n} ({mb} MB)`; `LVINUX_MAPPING_BURST=1` (default off) logs
  on the presenter's ~1 s tick the committed buffers made since the last tick when
  there are ≥ 64, with the window in UTC for `journalctl -k --utc` and the AS pool's
  share in the split. Tests `memory_is_counted_freed_only_past_the_last_fence`
  (`hwrt.rs:7907`), `the_mapping_burst_threshold_sits_above_the_measured_scene_rate`
  (`:7958`), `the_mapping_burst_window_is_written_in_utc` (`:7971`),
  `the_mapping_burst_line_names_its_window_and_the_as_split` (`:7980`); red runs
  deferred with E1/E2.
- **cpubatch, switch audit** — ten new switches and four touched or referenced ones
  audited against four criteria (a docs row, read-once, an inert off path, recorded
  evidence); report `target/impl-switch-audit-report.md`. Every `LVINUX_*` name in the
  tree now has a row (1,009 distinct at that snapshot; `LVINUX_MAPPING_BURST` added;
  the 2026-12-10 recount finds 1,050 names in the working tree (1,009 at `d2395db2`), 989 of them runtime catalog rows), the AB-following
  list read 54 names at that snapshot (the 2026-12-10 recount measures 80
  macro-read names), and the location cells were re-pinned to the gate snapshot
  (`AS_POOL` `hwrt.rs:3205`, `AVX2_DIFF` `shadow.rs:4153`, `MESHLET_CHECK` `:945`,
  `TX_MISSING_OUT` `:1006`, `TLAS_FRESH` `:166`, `TITLE_AFFINITY`
  `kernel.rs:1152`, `MEMORY_REPORT` `residency.rs:907`, its row now saying the
  periodic census forces the line). Decisions: the two SandBar port switches
  (`LVINUX_HW_RT_MESHLET_CHECK`, `LVINUX_HW_RT_TX_MISSING_OUT`) stay **on unless
  `0`** — they fix visible fidelity defects (stale meshlet decodes; the giant sliver
  at the world origin), so the next window's baseline carries both and an off arm
  must set `=0`; the four direct-macro rows gained the `LVINUX_AB` note. Gap: heap
  stage 2's transport (`LVINUX_HEAP_FEED`, default off) has no red perturbation yet.
- **wave gate (static), 2026-12-07 17:07–17:12** — on the frozen tree, fingerprint
  identical before and after the runs: clippy `--all-targets` EXIT 0 (2m12s),
  `--all-targets --all-features` EXIT 0 (37s), `cargo xwin test --workspace --no-run`
  EXIT 0 (1m31s), `cargo xtask policy` 488 files ok (`target/gate-*.log`). No game
  run, no device, no Wine execution in this window.
- **heavy-e1, research** — a bounded, device-free web sweep on that same crash family:
  public reports of the `gpu_vaspace.c:1846/4155` asserts, `intermapRegisterDmaMapping`
  insert failures and the `btreeUnlink+0x397` unmap BUG under driver 620.85.02, which
  branches are affected or fixed, and mitigations split into evidenced vs speculative;
  deliverable `target/research-nvrm.md`. Game identity never enters a query. Result,
  re-verified by the lead against the primary sources: the crash is upstream issue
  #1540 (open, no staff reply) and the fatal path is R620-only — in 620 the failure
  path of `intermapRegisterDmaMapping`'s second `btreeInsert` unlinks a still-live
  `VirtualMemory` from `DevMemoryTable`, so every `Failed to insert new mapping node`
  corrupts the btree and the next teardown faults in `btreeUnlink`; 615.78.08 and 580
  lack it. Open one-file fix PR #1542 (+6/−1, `src/nvidia/src/kernel/rmapi/mapping_list.c`,
  head `4e49e2a9`) guards that unlink with `bDevMemoryTableNodeInserted`; community
  confirmation on stock 620.85.02 + CachyOS kernel 7.3.7-2-cachyos (our exact pair),
  21 insert failures mid-game with a clean exit after patching. No released driver has
  the fix; 620.85.02 notes carry nothing. No `NVreg_*`/kernel/Wine/proton knob in the
  record affects this family.
- **heavy-e1, driver-fix prep** — device-free preparation of the #1542 DKMS build:
  scratch clone of `open-gpu-kernel-modules` at the 620.85.02 tag outside the repo,
  `git apply --check` for #1542 and the complementary VA-bookkeeping #1532, and the
  exact recipe/rollback/falsifier in `target/driver-fix-plan.md`. No install, no
  depmod/modprobe, no sudo: the swap from `linux-cachyos-nvidia-open` to a patched
  `nvidia-open-dkms` is the operator's decision at a card-idle moment.

Deferred execution queue for the first post-g6me window, before any game run: heavy-e1's
focused test greens and sabotage reds under Wine (E1 and E2); the as-pool bucket/parity
tests; the lease-trim, census, mapping-burst and freed-split pure tests (the census S1–S4
redo was cut by the freeze, its report says so); heap stage 2's source tests
(`heapfeed.rs:933/951/978`, the both-switches-off gate `:885`) and a red perturbation of
`host::heapfeed::on()`. Then Run #8, the `THIN=0 ± DRAIN` artefact pair, with
`LVINUX_CONST_HASH=1` riding along (on-change logging only, no behaviour) and
`LVINUX_AS_POOL=1` as a separate arm once its tests are shown green. The census counters
verify themselves in that log (residency repeat lines, the extended pool census,
`over budget by` on the memory line, `freed past their fence by kind` on the BLAS line,
and `mapping burst:` lines under `LVINUX_MAPPING_BURST=1`); heap stage 2 is
compile+pure-test green only until its stage-3 A/B, which is not before Run #8.

## Static implementation waves (2026-12-06, no runs — the box is out)

The run matrix is closed (driver reinstall pending), so these waves implement
levers and merge fixes **without** running the title. Every behaviour change
is behind a switch that defaults to the old behaviour, so nothing here alters
a future baseline until the switch is set; each lane proved its predicate with
an out-of-repo model under `rustc`/`python3` and showed the model red under a
deliberate perturbation (the sabotage rule), because the Windows-only unit
tests compile but cannot execute on this host (no wine).

| lever | switch (default) | lane | evidence |
|---|---|---|---|
| i1 `and`-tree canonicalisation in the DXIL optimiser's REUSE key: flattened, SSA-sorted, deduped leaves | none — bit-exact, always on | rev-shader-opt | test: a 32-assignment tree drops 871→156 instrs (expect), 576→4 `and`s (actual); sabotage red (45 vs 4). Suite `384 passed; 0 failed; 2 ignored` |
| MAP_RUNS soft views: run views split at holes, lazy aliases included, overlapping views refused | `LVINUX_MAP_RUNS` (off) | rev-hle-a | host model of the split/merge predicates, two sabotages caught; clippy/test-no-run exit 0 |
| Reflex: `slReflexSleep` bound, frame+1 token after the sim fence; `slReflexSetOptions(eOff)` at device creation | `LVINUX_REFLEX_SLEEP` (off) | rev-gpu-stream | model: off → None, on → frame+1, never ahead, wraps; sabotage red |
| DLSS-G VRAM estimate one-shot on the FG-on transition (request 1<<2, restore 1<<3) | none — one call per transition | rev-gpu-stream | header-checked against `sl_dlss_g.h` v2.14.16; gates exit 0 |
| PCL markers at the FG-ready present (sim start/end, submit start/end) | none — only when a PCL callback is bound | rev-gpu-stream | no callback → unchanged silence; ABI values cross-checked |
| `slSetFeatureLoaded` binding + DLSS-G feature flag helper | none — call sites gated by the FG ask | rev-gpu-stream → rev-gpu-host | core-export ABI check (`sl_core_api.h`), `FEATURE_DLSS_G = 1000` asserted |
| DLSS-G `eOff`: plain DXGI swap chain while FG is off, proxy while on, re-made after a present; keep-old-chain on failure | none — follows the FG ask | rev-gpu-host | 4-sabotage model; clippy/test-no-run exit 0; shared-tree clippy re-gated 0 |
| Descriptor `again` rechecks served after fresh slots | `LVINUX_FRESH_SLOTS` (off) | rev-gpu-desc | model 5/5 with a forced-order red case; gates exit 0 |
| Per-`Shadow` content revision (prereq for skipping unchanged BLAS) | none — counters only, dead until its consumer | rev-gpu-draw | 15 bump sites, `revision(address,len) -> Option<u64>`; model red→green |
| Skip a BLAS whose request and input revisions are unchanged: key = request field-for-field + one shadow stamp per consumed range; invalidated by copies/evictions/new buffers | `LVINUX_SKIP_UNCHANGED_BLAS` (off) | rev-gpu-cmd | model green, sabotage red ("a bumped copy was skipped"); gates exit 0; counters `STATS[16]`/`BUDGET[10]` |
| Driver-safe close: drop the presenter (swap chain/back buffers/composers) behind a 2 s `try_lock` deadline, trim the spare pools, log the card before/after, then `TerminateProcess`; size every pool from the card's budget less a default 2,048 MB headroom | none — always on (`LVINUX_VRAM_HEADROOM_MB=2048`; `=0` restores the whole budget) | rev-gpu-host (host.rs) + rev-hle-a (lifecycle.rs) | sabotage: `lvinux_gpu::host::shut_down` refused `error[E0603]: module 'host' is private` (lifecycle.rs:1202, rustc 101), crate-root path builds; lead workspace gate 2026-12-06 07:36Z — clippy both feature sets, `test --no-run`, `xtask policy` (480 files) all exit 0 |

Wave gate (2026-12-06 03:05Z, tree settled): workspace clippy `--all-targets`
both feature sets exit 0, workspace `test --lib --no-run` exit 0; the two
host-runnable suites pass — `lvinux-shader` 384 passed / 0 failed / 2 ignored,
`lvinux-formats` 91 passed / 0 failed / 7 ignored. The Windows-only unit
tests compile but cannot execute here (static-only, no wine); each lane's
bounded model is the discrimination evidence.

Re-gate after the close-crash fix (2026-12-06 07:36-07:39Z, HEAD `a8fd97a0`,
six working-tree files): workspace clippy `--all-targets` both feature sets,
workspace `test --no-run` and `cargo xtask policy` (480 files ok) all exit 0.
The gate builds the Windows target (`cargo xwin ... --target
x86_64-pc-windows-msvc`); a plain host-target build cannot compile this
workspace. Note for the next baseline: the headroom row changes pool sizing
from the whole DXGI budget to budget − 2,048 MB, so the picture and the
`the card's own ... in use of a budget of ...` lines will differ from the
2026-12-06 05:56Z run, which spent 10,248 of a 10,277 MB budget.

Close-fix coverage, second wave: every path the coverage grep found now
passes through `shut_down`. The title's own `exit`/`ExitProcess`
(`kernel.rs:369-384`) call it in the Windows arm before `crt_exit`/
`ExitProcess` (+19 lines; sabotage wrong-path E0603 at `:1406`/`:1420`).
The F1 menu's SAVE_QUIT and every restart end through `Menu::
end_with_shutdown` (`menu.rs:1447`), which spawns the `lvinux-shutdown`
thread — `catch_unwind(crate::shut_down)` then `TerminateProcess` — and
returns at once so `Presenter::show` releases the presenter mutex for the
quitter's `try_lock`; wired at `:1518` (restart, after `new_console`) and
`:1767` (SAVE_QUIT); spawn failure falls back to the old direct terminate.
Ordering model under `vic-research/scratch/close-menu-model/`: green
(`acquired_ms=160`, never while held), red under direct-terminate-restored
and inline-in-lock (`acquired_ms=2005`). Re-gate with the second wave
(2026-12-06 08:19-08:21Z, nine files): clippy both feature sets,
`test --no-run`, policy (480 files) exit 0. Effect still unproven until a
real close.

Known gaps: none of the switches has an in-engine number yet — no row
carries a gain figure until the box returns. The BLAS-skip consumer was
re-scoped from `nothing_new` (proven stale: it is freshness relative to the
copy's own refresh, not to the BLAS build) to a revision-keyed key and has
landed default-off with its invalidation set (copies, evictions, new buffers,
in-batch repeats) and the `nothing_new` half covering pending title and
shader writes; the DLSS-G `eOff` row needs an A/B of the fork's 14-vs-20-fps
ready-but-off claim (the feature-completeness matrix's FG row, below) once
the matrix reopens.

## Ground truth used for ranking (measured, 2026-12-01, Linux/Proton, RTX 5070)

- Native 2560x1440, RT on, no frame generation: light shot 205.7 ms
  (`lvinux-nvidia-play-20261201-152515-360.log`, 15:28:18Z; the "150 ms" is that
  run's cardmeter line — 150.0 ms card time in the title's 184 lists, not a frame
  line; `preparing per frame` reads 150.2 ms 3.7 s later); heavier
  shots 206.0-206.9 ms; heaviest 594.4 ms; the card is the wall (title-list card
  time 97-100% busy). All shots are `lvinux-p23.exe` in one 2026-12-01 session
  (10 logs, 15:16-18:22Z, one prefix `lvinux-prefix-cachyos`); the 445.17 ms
  d9978 line exists only in the 594.4 ms log
  `lvinux-nvidia-play-20261201-180547-360.log` (18:15:46Z; frame line
  18:18:08Z).
- Frame/card-list ratio 1.16-1.17: the layer's own overhead is ~15-17%.
- Heaviest frame: one dispatch `d9978c76c746d809` (CS_ReconstructRaymarchClassifiedFull)
  is 445.17 ms of 594.4 ms (75%), 1.0 bindings, 459.5 ms each; next largest 24.8 ms.
  Its DXIL is 1:1 with native ISA on control flow/bounds/texture ops, but it is 2.76x
  the native instruction count and ~29% exact-RDNA float emulation (a-shader-rt);
  whether those fixups are hot is exactly the R1a A/B, not a settled refutation.
- RT is fully hardware already (14/14 ray-query programs lifted, DXR 1.1 RayQuery;
  the 445 ms pass has no ray-query intrinsics). Software BVH builder is 3x slower.
- Refuted/neutral: VRAM pressure (445 ms at 639 MiB free vs 16.68 ms at 4 MiB),
  control-flow/bounds/texture translation inflation (1:1; the float-emulation term
  is open, see R1a), `LVINUX_SWEEP_AHEAD` settle (fixed: default flipped, build
  p24), `LVINUX_LATE_WAIT_LISTS` 256->512 (neutral), RELAY_COPY/SUBMIT_SPLIT
  (neutral). The 30 fps native goal is the title's cost, not the layer's (4-5x).
- Caveat (a-mem), resolved for the baseline: the diag build calls `GetThreadTimes`
  per submission (`copystat.rs:1529-1533`), a wineserver round trip; Slaktarn
  measured 17.0 vs 23.5 fps under Wine between diag and release. The 150/206/594 ms
  runs are release: all shot logs are release `lvinux-p23.exe` runs (the only p24
  log is a separate light scene) and none contains the `diagnostics` feature string
  (a-shader-rt). Re-check the profile
  before trusting deltas from any future diag-build bench.
- Runner identity (a-sync, **pinned**): all 150/206/594 hits ran on
  `Proton-CachyOS-vkd3dm` — the CachyOS base whose proton script and `version`
  file are byte-identical to `Proton-CachyOS Latest` (sha256 `6de15355…`,
  `cachyos-11.0-20261015-slr`) but whose
  `files/lib/wine/vkd3d-proton/x86_64-windows/{d3d12,d3d12core}.dll` are the
  vkd3d-proton **3.2.0 debug** build (624,441 / 20,579,977 B, mtime 2026-11-30)
  instead of stock 3.1.0 (118,784 / 6,336,512 B, Oct 20). Evidence: the prefix's
  `config_info` (mtime 07:21Z, before every run) names
  `.../compatibilitytools.d/Proton-CachyOS-vkd3dm/files/lib/…` and
  `default_pfx`; Proton rewrites it only when the version or a prefix_info field
  changes, and `version` (written every run) still reads `CachyOS-11.0-100` at
  18:34Z; the Nov 30 Proton log shows `PROTONPATH` at the vkd3dm folder on this
  prefix. Faugus's stored `default-runner` is still `Proton-CachyOS Latest`
  (`~/.config/faugus-launcher/config.json:9`) — the per-run dropdown was the
  overlay; the docs' Experimental PROTONPATH (`docs/linux-proton.md:38-42`) is
  stale. R11's duplicate and both A/B arms must therefore use the vkd3dm folder
  (same vkd3d DLLs on both sides), not stock Latest.
- Build environment: `lvinux-gpu` is Windows-target-only (`windows`/`windows-sys`
  under `[target.'cfg(windows)'.dependencies]`, `crates/lvinux-gpu/Cargo.toml:34-36`),
  so rust-analyzer on the Linux target floods false unresolved-item errors across
  `ambient.rs`/`resource.rs`/`list.rs`/… — ignore them. The compile gate is
  `cargo xwin build --release --locked -p lvinux --target x86_64-pc-windows-msvc`
  (`docs/linux-proton.md:20-24`; p23 took 5m27s, BUILD-EXIT=0). Host-runnable tests:
  `cargo test -p lvinux-shader --lib`; adapter/Windows-only tests need a rig.

Ranking: card-side ms/frame first; CPU-side items only if they free the card (idle
between submissions) or VRAM, not by their CPU totals.

## Already in the tree — verify/enable, do not reimplement

| Item | Where | Default | Evidence / note |
|---|---|---|---|
| GPU-read-only UAV clipping | `shadow.rs:4277-4292`, `host.rs:4572-4596,16410` | **on** (`=0` disables) | Same idea as SandBar `LVINUX_GPU_RO_SKIP` (their findings: native 1440p 13.70->14.50 fps, preparing 75.6->65.0 ms). Already ours; confirm the `gpu_ro_left` counter on a run. |
| Descriptor-heap store hooks | `crates/lvinux-gpu/src/heap_hooks.rs`, `lvinux-loader/src/heap_sites.rs` | **off**, `LVINUX_HEAP_HOOKS=1` | SandBar's 35 ms -> 1.3 ms heap sync on Windows. Ours exists; needs an A/B and STRICT trace to prove every writer hooked. |
| Heap pass at submit | `host.rs:13572-13576` | **off**, `LVINUX_COMING_AT_SUBMIT=1` | SandBar default. Their doc: do **not** combine with `LVINUX_SUBMIT_SPLIT` (glitched). |
| Submit frames ahead | `queue/behind.rs:817-828` | frames **1**, depth **64** | SandBar defaults 2 / 128 since `401d7eaf`: present wait 11.8 ms -> 0, card idle 18.3 -> 8.1 ms/frame, fps unchanged within noise. Ours only needs `--set LVINUX_SUBMIT_FRAMES=2 --set LVINUX_SUBMIT_DEPTH=128`. |
| Window grid / tails | `shadow.rs:9199-9312` | 1024 KiB, tails **off** | SandBar defaults 256 KiB + tails: +2-3 fps, ~1 GB less VRAM, arena refreshes 15.7 vs 23-25 ms (RTX 3080, Series S, 1280x720). |
| Process-memory walk | `procmem.rs:201-206` | **off**, `LVINUX_PROCMEM_WALK=1` | Now opt-in (LowStutter `0e031c1e`): the walk holds the address-space lock, 0.3–1.1 s every 5 s (#4315). SandBar saw the same and turned it off. |
| Alias views direct | `texture.rs:461-474` | **off** | Mandy measured direct copies frame -2.6+-0.9 ms; enable ours first (SandBar item 5 precondition). |
| Leila patches 0005-0008/0011/0013/0014/0026-0030, watchdog, fault-page recycling | symbol-verified | present | 32-patch series on V engine `9300875` (ancestor of our HEAD); most of it is already ours. |

## Ranked implementation list

### R0. Title-side levers (opt-in; they change the picture)
**R0a. ReVIctory RT/GI preset patch — the only measured lever aimed at the GI cost.**
- Source: `/home/sanjxz/vic-research/revictory` (HEAD `925ac0a`, GPL-3.0-or-later);
  `crates/lvinux-loader/src/rt_preset.rs:40` (`PRESET1_AT=0x6b4d860`), `:45` (256
  expected stock bytes), `:66-130` (Balanced/Performance), `:166` apply, `:218`
  apply_asked; enabled from `apps/lvinux/src/run.rs:395`. Same title build (scarlett
  1.0.2.1). It halves screen probes/tile (4->2) and GI budget (24->12), drops
  VBuffer/reflection/alpha to quarter-res, trims trace distance 50->35.
- Our patch machinery exists: `lvinux-loader/src/prepare.rs:45` (RVA + expected +
  new bytes), call sites `apps/lvinux/src/run.rs:479,2047`.
- Why first: plausibly attacks the 445 ms `CS_ReconstructRaymarchClassifiedFull` and
  the 594 ms shot. Keep opt-in and A/B per site; it is a visual-quality trade.
- **Never commit the 256 bytes** (game data). Verify by length + BLAKE3 like
  `lvinux-loader/src/frame_rate.rs:41,110,215`.
- **Port plan (a-leila, 2026-12-02)**: runtime in-memory patch of the 256-byte
  `PRESET1` entry at `PRESET1_AT = 0x6b4d860` (four presets at `+0x6b4d760`, indexed
  by `globalIlluminationQuality`, live 1 on Series X; getter `+0x5451e10`). `apply`
  bounds-checks, reads the 256 bytes, compares all to `EXPECTED_PRESET1`, then
  `VirtualProtect` + copy + restore, once at `run.rs:394-395` after mapping before
  any title thread. Fields: both profiles `+0x04` 4->2 (probe layers per 32x32 tile)
  and `+0x40` 24->12 (GI budget); balanced `+0x08` 1.0->0.5, `+0x50..0x5c`
  0.3/0.4/0.3/0.3 -> 0.2/0.3/0.2/0.2, `+0xdc/e0/e4` 50.0->35.0 (f32 — the doc's
  "fp16" comment is wrong: stock bytes `00 00 48 42` are 50.0f32). Performance:
  `+0x08` 1.0->0.35, `+0x20/24/28` 1->2 (VBuffer/reflection/alpha quarter), glossy
  and specular ramps, `+0xbc..0xc0` 1->0, trace distance 50->0, cache tier `+0xf8`
  5->3. **No measurement exists in ReVIctory**; "targets 30+ fps" is a design target,
  not data. Expected if probe/march-scaled: 445 -> ~160-310 ms; if per-pixel, only
  the 0.7x march applies (~310 ms); the performance profile may simply delete
  passes. Only an A/B decides.
  Confirmed externally (a-revictory): ReVIctory main is unchanged at `925ac0a`; the
  preset code landed 11-29 with tests only, the docs' suggested A/B was never run,
  and no 445/594/d9978 figure exists in main or any of the 8 open PRs (issues
  disabled); the only quantitative RT datum is "rays add ~29 ms" on an RX 9070 XT.
  R0a can only be settled by our own run.
  Clean-room: `EXPECTED_PRESET1` is 256 bytes of the game's table (its tests embed
  it) — not portable. Read the 256 bytes at runtime, verify a composite scalar
  signature (u32@0x00=32, u32@0x04=4, f32@0x08=1.0, u32@0x20/24/28=1, u32@0x40=24,
  f32@0x50=0.3, f32@0x54=0.4, bytes@0xbc..0xc0=1, f32@0xdc/e0/e4=50.0, u32@0xf8=5;
  exactly one hit), mutate only the documented offsets, write back, log old->new per
  field. Synthetic tests only; optional `LVINUX_RT_PRESET_SCAN=1` discovery mode,
  pinned RVA path first. Gate on `lvinux_game::identify` (`lib.rs:141`,
  `KnownBuild.blake3:56`); patch template `frame_rate.rs:117-128`; call beside
  `run.rs:715-716/765-767` before `spawn_main:842`. Do not use `prepare.rs:49`
  (needs old.len==new.len -> 256 stock bytes) or `apply_title_patches`. Env
  `LVINUX_RT_PRESET=balanced|performance`, default off; Series S may be
  inert/wrong; in-game settings changes may re-index the table. Falsifier: d9978
  card time and the 594 ms frame improve <10% or visuals are unacceptable -> R0a
  dead on this dispatch; record the measured numbers.
- **Verified on the operator's exe (a-sync)**: `/home/sanjxz/Games/
  GTA6.Xbox.v1.0.2.1-CYBERLEEK/game_scarlett_master.exe`, 120,181,760 B, BLAKE3
  `b99f876b…` = the retail constant — identity confirmed. RVAs 0x6b4d760/0x6b4d860
  map into `.data` (file 0x6b4c360/0x6b4c460). The live entry (i=1) matches
  a-leila's composite signature field-for-field (32, 4, 1.0; 1,1,1; 24; 0.3; 0.4;
  four 1 bytes; 50/50/50; 5). Entries 0 and 3 carry different payloads (i=0:
  @04=2, @40=12, 0.2/0.3, bytes 0, DCS 0, @f8=3; i=3: @00=8, @04=1, @20-28=0,
  @40=32, DCS 50, @f8=5); i=2 duplicates i=1. The GIQ->index mapping itself is
  still unproven.

**R0b. xmem PR #133 — LOD/cull overrides.**
- `LVINUX_LOD_SCALE` (0.05-1.0), `LVINUX_SMALL_CULL` (0.25-16),
  `LVINUX_VEHICLE_LOD_BIAS` (-2..4); sites `lvinux-loader/src/detail.rs` (new in
  the PR; offsets +0x224360a/+0x2243651/+0x2243720, globals `LOD_SCALE_GLOBAL`
  0xa15e200 etc.; a 500 ms hold thread because the title re-stores 1.0), called
  before execute in `run.rs` (~line 310).
- **Mechanism (a-xmem, PR `df5e808`, open)**: three sites in
  `CSettingsManager::ApplySettings` (+0x22434a0) of `game_scarlett_master.exe`
  1.0.2.1, discovered by hardcoded RVA (credited ToLIManl/LVInux-Hydra `ecbd78be7`
  "Stage 14"); no signature scan, config or build hash. Each site is byte-guarded
  (expected original 16/16/13 bytes; on mismatch it logs Differs and leaves that site
  alone). LOD_SCALE stores the asked scale to +0xa15e200 and hands it to the
  derivation `clamp(s,0,1)*950+50 -> +0x6b520b0`; SMALL_CULL writes the threshold to
  +0x684984c; VEHICLE_LOD_BIAS stores to +0x8fe0850 without calling the setter. The
  500 ms hold thread re-stores the globals because the title's LOD startup
  (+0x1df5040) writes 1.0 about 40 s in (up to 16 "put back to what was asked" lines).
- **Non-portable as-is**: the PR ships 45 bytes of the title's machine code in
  `Site.bytes` (plus 49 in its `resolution.rs:149-167`) — forbidden by
  `docs/asset-policy.md:9-15`. Portable form: BLAKE3-64 of each region (as our
  `frame_rate.rs:112-118`, `native_1440p.rs:29-34`); the RVAs/globals are allowed and
  the replacement encodings are generic x86 (`mov eax,imm32; mov [abs],eax; vmovd
  xmm0,eax; nop`, etc.).
- Measured (their repo, RX 9070 XT, head `df5e808`): lod 0.1 vs 0.6 -> mean frame
  30.5->24.3 ms (-6.3+-0.9), p90 -10 ms, draws 4,140->2,918, submitting thread
  -1.8 ms. Hydra (RTX 3060, 1080p at 0.667): world draws 4,069 -> 2,674 at
  0.35/2.5/0.5 and 2,369 at 0.25/3.5/1.5, median 17.4 -> 21.7 fps. PR also cites
  our issue #446: settings.xml route (lodScale 1.0->0.6,
  grassLod 0.8->0.4, three effects off) 5,945 draws/172 ms -> 4,212/125 ms on an
  RTX 3060.
- **Port plan (a-xmem)**: our build is the same 1.0.2.1 retail (`b99f876b...`,
  `lvinux-game/src/lib.rs:56`); our `frame_rate.rs` already hash-gates a site at
  +0x224359a (58 bytes, ends 0x22435d4), 54 bytes before the PR's LOD site — no
  overlap, and the runtime hash is the build guard. The right hook is the post-map
  hash-gated block, **not** `apply_title_patches` (`run.rs:479`, pre-map, needs
  literal old/new bytes and bakes each value into a cached image): call from
  `run.rs:714-718` (or after the frame-rate block `:753-785`) a new hash-only
  `lvinux-loader/src/detail.rs` modelled on `frame_rate.rs:109-280`. Hook block
  exactly after `:785`, before the `!execute` return at `:786`: `#[cfg(windows)] if
  execute`, using `image.base()`/`size_of_image` (the expression at `:715`) and the
  retail hash from `:454`; it must run after the frame-rate block so each hash covers
  the final pre-execute bytes, and the regions do not overlap (frame-rate site
  0x224359a..0x22435d4, LOD site 0x224360a). lvinux-loader does not depend on
  lvinux-game (`crates/lvinux-loader/Cargo.toml:9-17`), so keep a local
  `RETAIL_BUILD` constant plus `LVINUX_ALLOW_MODDED`, mirroring
  `native_1440p.rs:36-41`. Degrade **per site**, not all-or-none (the env switches are
  independent): `Done | Differs | Failed`, a Differing site logs and is skipped while
  the others still apply; hold only Done globals, and start no thread if none is Done
  (unlike `frame_rate.rs:224-260`, whose three reads are one coupled setting).
  Keep the BLAKE3 constants in the module, never in tracked docs (policy flags long
  hex runs); they are signatures, and a mismatch means Differs/no write. Replacement
  encodings are generic x86 computed in code, never title bytes: LOD 16 bytes
  `mov eax,imm32; mov [rip+rel32],eax; vmovd xmm0,eax; nop` (clobbers eax, scratch
  here — frame_rate already sets eax in the same function), SMALL_CULL 16
  (`mov dword [rip+rel32],imm32` + 6 NOPs), VEHICLE 13 (10-byte store + 3 NOPs);
  metres `clamp(s,0,1)*950+50` held in 0x6b520b0 too. Hold thread `lvinux-detail`,
  500 ms, volatile u32, globals bounds-checked against `size_of_image`, unlimited
  restores, first 16 corrections logged, explicit `stop()` after `main.join()`
  (`run.rs:843-845`); env parsing as in the PR. Effort ~4-6 h plus tests. Tests:
  synthetic VirtualAlloc page apply/guard/hold; sabotage (one byte flipped ->
  Differs, nothing written; wrong build -> no write; a removed hold write turns the
  hold test red); parse rejects 0/NaN/out-of-range. Acceptance before shipping:
  draws/frame >=20% down and heavy shot >=5% faster (or normal-play mean >=10%);
  measure with `LVINUX_CARD_TIME=1`, cross-check `LVINUX_THIN_REPEAT=1`.
  Pre-check first, zero code: the title's `settings.xml` `advancedGraphics` route
  (issue #446: 5,945 draws/172 ms -> 4,212/125 ms); if draws do not drop, stop.
  The settings route has no hold — the title's +0x1df5040 startup still writes 1.0
  about 40 s in, so measure early and late. Risk: the lever cuts draws/raster/
  submitting time, not the 445 ms d9978 dispatch, so the worst shot may barely move.
- Zero-code route: edit the title's `settings.xml` `advancedGraphics` (outside the
  repo). Cuts draw count, not the 445 ms raymarch dispatch; pop-in is the cost.

**R0c. ReVIctory title settings knobs.** `lvinux-loader/src/title_quality.rs:50`
KNOBS (`globalIlluminationQuality` +0x58 max 7, directional/local shadow, volumetrics),
thunk +0x504c1b0 at `:147`, apply +0x22434a0 at `:157`, call site clone `run.rs:354`.
Runtime A/B without rebuilding; coarse dial-down, picture change, same no-game-bytes rule.

### R1. Translator form levers — two independent ports
**R1a. NVIDIA exact float forms (`host_float`).**
- Source: `readmet3xt-lab/foxhound` commit `9b11fac`; `ProjectLeonida/mandy`
  `d3d12/crates/leonida-shader/src/emit/mod.rs:383-413`, `lower.rs:1845-1866`.
- Idea: extend the exact-form translation (today only `host_rdna()`:
  `lvinux-shader/src/emit/lower.rs:1010-1036`, `emit/mod.rs:511-531`,
  `emit/lower/minmax.rs:28,54`, call site `lvinux-gpu/src/host.rs:1887`) to
  NVIDIA with a bit set `MAX_MIN|LEGACY|MED3|ZERO_SIGN`, so shaders emit plain
  FMax/FMin/med3/legacy-mul instead of spelled-out compare/select forms.
- Measured (their hardware, their replay): `CS_GatherRaymarchedLocalLightsClassified30`
  5.0 -> 1.2 ms; pipelines 50.7 -> 40.3 and 44.4 -> 36.5 ms (2 of 4 replays, other 2
  unchanged, RTX 4070 SUPER). 3090 Ti: 33.3 -> 33.9 fps. Bit-exact test in-tree.
- **a-shader-rt, d9978 itself**: of 8,245 IR ops, 529 are `legacy_mul` and 116
  min/max fixups (~29% of static instructions; at 4-6 extra ops each that is
  ~2.8k extra ops, ~34%), concentrated in the hot blocks
  (bb6046 55/391, bb7034 46/350, bb7426 33/151 zero-selects); dd24 547+66/12,654
  (~17%), f22a 84+162/12,421 (~11%). Content scaling alone does not prove the code
  is efficient (our DXIL is 2.76x the native count); this A/B separates the two.
- Fast probe, no code change (hardened runbook, a-foxhound, 2026-12-02):
  `LVINUX_HOST_RDNA=1` + `LVINUX_RDNA_FLOAT=15` (our RDNA ALL = MAX_MIN|
  LEGACY|MED3|FRACT = 1|2|4|8; the fork port adds ZERO_SIGN=16; 13 = 15 without
  LEGACY, the dominant term) vs `0`. **Route correction: the outer-env form does
  NOT work for `lvinux play`** — play strips every inherited LVINUX_* not in
  KEPT (`play.rs:1369-1373`, `stale_switch :197-199`, `KEPT :173-195`) and writes
  its own settings map (`:1374-1377`), so use `--set`; the ps1 `-More` reaches
  the env only because `play-foxhound.ps1` runs `lvinux run` (`:394-400`
  export, `:437` run --execute; log prefix `lvinux-nvidia-<ts>`) — never mix
  routes across arms. Reads: `LVINUX_HOST_RDNA` once at device creation
  (`host.rs:1884-1887`, forced only by exactly "1"), stored `lower.rs:1064-1066`,
  `host_rdna()` `:1075-1081`; its only consumers are `minmax.rs:31/:57`,
  `lower.rs:4608/:4660` and `host_settings()[3]` (`:1057`); `RDNA_FLOAT` parsed
  once (`emit/mod.rs:511-517`), masked to 15 (`:536-545`), bits `:520-534`, and
  is inert without host_rdna. Retranslation proof: `host_settings` = [max_wave,
  view_heap_limit, raw_views, host_rdna] (`shader_cache.rs:210-215`; ELSEWHERE
  `:1040-1048`), so A's key cannot match baseline entries; the usable release
  line is `shaders from the cache and translated so far` with `hits=`/`misses=`
  (`queue.rs:1349-1351`, frame 256 and each power of two, cumulative): A's
  warm-up run must END above the baseline miss count, B must show the baseline,
  the measured A run starts at its warm-up's misses and stays flat; if A's first
  run shows baseline misses the arm never reached the translator (abort, not a
  null result). Do not rely on the debug `shader translated and cached`/
  `shader from the cache` lines (release logs cap at INFO, `logging.rs:16-28`).
  Lines: `--set LVINUX_CARD_METER_PIPELINES=1` (meter on by default;
  `LVINUX_CARD_METER=0` disables — never here); every 256 frames
  (`cardmeter.rs:353-375`) the `card time by pipeline` table rows read
  `pipeline {ms} ms a frame in {n} bindings ({us} us each): {name}`. Read
  `compute d9978c76c746d809` (baseline 445.17 ms, 1.0 bindings, 459,533 us; run
  M 18:15:46-18:20:59, `run-notes-20261201.md:414-422`) expecting 350-420 ms,
  and `compute dd24ff46af3ae6ee` (heavy 30.29, light 8.83; run H 16:17:30,
  `:328-332`), cross-check `compute f22a76fcb967ee59` 24.8 ms. Live secondary:
  `--set LVINUX_CARD_TIME=1 --set LVINUX_CARD_TIME_EVERY=1` prints
  `card_time.rs:264-272`, but 445.17 is a cardmeter number — decide on the
  cardmeter table; the row runs first-bind to the next distinct pipeline or
  list end (`host.rs:12297-12309`, `cardmeter.rs:191-227`), so it includes
  un-stamped work after the dispatch: a drop is real, flat alone does not prove
  the dispatch unchanged. Falsifier: <5% or inside run spread -> stall-bound,
  dead at this shot (occupancy math above, 226x peak-issue); a binding failure
  aborts. Optional attribution 13 vs 15 isolates LEGACY. Fixed: p23 both arms
  (a rebuild moves `LVINUX_TRANSLATOR` via `build.rs:24-28` and invalidates the
  whole cache), Proton-CachyOS-vkd3dm/umu-run, prefix
  `lvinux-prefix-cachyos`, `VKD3D_DISABLE_EXTENSIONS=VK_NV_raw_access_chains`,
  same save/route, release not diag, mute sinks. Launcher defaults ride both
  arms and are KEYED (`SAMPLED_MARKS=1 play.rs:138`, `NAN_SCRUB=1 :119`,
  `EARLY_DEPTH=1 :129`): never vary or re-add via `--set`; SWEEP_AHEAD/
  LATE_WAIT_LISTS unset. Commands: A = the 15:25 play command +
  `--set LVINUX_HOST_RDNA=1 --set LVINUX_RDNA_FLOAT=15 --set
  LVINUX_CARD_METER_PIPELINES=1`; B = both =0; each log's first line
  (`play.rs:1364`) must show the names. ABBA: warm-up A, warm-up B (A pays
  translation; B proves baseline hits), then measured A B B A; adopt only if
  both A beat both B on the d9978 row in both pairs and the heavy frame agrees,
  all binding checks clean.
- **R1a executable extras (a-foxhound, 2026-12-02):** B keeps
  `LVINUX_HOST_RDNA=1` and sets only `LVINUX_RDNA_FLOAT=0` (`host_rdna() =
  bits & 15`, so 0 = the default/NVIDIA translation). Both arms share one fresh
  cache outside the repo via
  `--set LVINUX_CACHE_DIR=/home/sanjxz/vic-runs-keep/r1a-cache` (empty;
  `config.rs:107/:176-179`; shader cache `<cache>/shaders`, `run.rs:587`), and
  both warm-ups are cold there — each must END with misses above its start, and
  each measured run must stay flat. There is **no log line naming the float
  forms**: the runtime arm is the header + key + misses; the codegen effect is
  proved offline on the dumps: `LVINUX_EMIT_OUT=<dir> LVINUX_HOST_RDNA=1
  LVINUX_RDNA_FLOAT=15|0 LVINUX_HOST_MAX_WAVE=32 lvinux-p23.exe translate
  <census>/d9978c76c746d809.dxbc --list`, then sha256 the DXIL dirs; 15 vs 0
  must differ in bytes/size for d9978 and dd24, and 0 must be byte-identical to
  an unset run — identical means the container exercises none of the four forms
  (stop, pick another). Offline prewarm cannot serve the forced-RDNA arm
  (`warm`/`precompile` never call `set_host_rdna`; only `translate.rs:274`
  honours it), so warm via game runs. Same-run scatter on d9978 was
  432.63/445.03/445.17 ms (~3%). Steps: offline diff (<=3 min) -> fresh cache ->
  warm-up A -> warm-up B -> measured A B B A (>=5 min each, last two cardmeter
  tables) -> decide; mute every sink.
- Cheaper vendor-independent form: SandBar `d3f93a2` (`LVINUX_LEGACY_MUL_FORMS`,
  off) applies the same reductions without `host_rdna` — port plan in R14 #1; its
  effect is the probe's upper bound.
- Port: add `set_host_nvidia`/`host_float()` bits incl. ZERO_SIGN, feed
  `host_settings()[3]` so the cache key updates, keep attribution comments.
- **Port plan (a-leila, 2026-12-02) — mostly plumbing**: `max_min` (`minmax.rs:31`)
  and `med3` (`:57`) already branch on `host_rdna()`; only `legacy_mul`
  (`lower.rs:4547-4577`) gains new code. Add `ZERO_SIGN = 16`, `HOST_FLOAT_ALL = 23`
  (MAX_MIN|LEGACY|MED3|ZERO_SIGN); AMD `ALL` stays 15 (never FRACT). New
  `host_float()` after `emit/mod.rs:517`, `set_host_nvidia`/`HOST_NVIDIA` at
  `lower.rs:1014-1020`, single dispatch at `host_rdna()` `:1029-1035`.
  `host_settings()[3]` and `translation_fingerprint` already hash the bits, so the
  cache key follows with no structural change; `HOST_FLOAT_DEFAULT=0` keeps the
  first commit cache-neutral, flip to ALL after the A/B. ZERO_SIGN asks the *factors*
  for zero (so a nonzero product underflowing to -0 stays -0) and must not
  early-return on both factors zero. Vendor: `indirect.rs:295` `vendor()` ->
  `pub(crate)`, call `host.rs:1885-1887`; offline `replay.rs:468-471` and
  `translate.rs:273-274`. Switch bookkeeping `shader_cache.rs:1038` must list
  `LVINUX_HOST_FLOAT` or the coverage test fails. Tests: foxhound's
  `host_forms_give_what_the_spelled_out_ones_give` (13 bodies, 169 triples incl.
  ±0/±inf/NaN/denormals, bit-identical) plus a translation-only emission test
  (different and shorter DXIL with the bit; byte-identical when only a
  non-applicable bit is set), with the `minmax.rs:31` early return as sabotage.
  Risk: MAX_MIN/MED3 native NaN/±0 choice; keep per-bit switches (e.g. `=5`) if
  sm_120 differs from Ada/Ampere. Ordered P1-P9 in a-leila's report; attribution
  "after readmet3xt-lab/foxhound 9b11fac5 (GPL-3.0)".

- **Reference implementation (a-mandy, 2026-12-02)**: `gitlab.com/BoyfriendOfMandy/
  lvinux-linux-nvidia` main, commit `8ef3456` (2026-12-01), GPL-3.0-or-later, based
  on our upstream `d4b5d51` — a crate-layout-identical working port:
  `emit/mod.rs:414-449` (`host_float()`, `HOST_FLOAT_ALL = MAX_MIN|LEGACY|MED3|
  ZERO_SIGN`, `parse_host_float`), `lower.rs:2169-2189`, and its own tree's
  `emit/dxil_tests.rs` + `emit/valu_tests.rs`. Use it as the shape reference for
  a-leila's P1-P9 (attribution kept). Their own Linux RTX 5090 boat run measured
  hostfloat ~0% (51.82 vs 51.81 ms, `notes/PLAYTEST-2026-11-30-5090.md:389`), and
  foxhound's 5.0 -> 1.2 / 4.1 -> 0.2 ms wins were in 2 of 4 night-drive replays
  (RTX 4070 SUPER); they default it only after a Proton bit-test. The d9978 probe
  still decides here.
- **Reference check (a-mandy)** — take its bits/parse/`host_rdna` dispatch and exact
  `legacy_mul` semantics, but **do not `git apply`**: its hunks sit at its own lines
  (host.rs @@1085 vs ours 1885; lower.rs @@2136/@@5809 vs ours 1018/4547;
  shader_cache @@47 vs ours 67; emit/mod @@397 vs ours 511). Corrections:
  `indirect.rs` is already refactored — only `vendor()` `:295` `fn` -> `pub(crate)`,
  do not duplicate it; keep our forced `LVINUX_HOST_RDNA` probe at
  `host.rs:1885-1887` and make one `vendor()` call
  (`set_host_nvidia(vendor == Some(0x10DE))`; with `=1` on NVIDIA both bits are set,
  but `host_rdna()` checks RDNA first, so the probe still means RDNA forms);
  re-export `set_host_nvidia` at `emit/mod.rs:143`; the KEYED array is `[&str; 47]`
  at `shader_cache.rs:67` -> 48, insert `LVINUX_HOST_FLOAT` beside
  `LVINUX_LDS_LOOP_ATOMICS` `:94` (coverage test `:1038`, filter `:1095`), not
  `ELSEWHERE` (it changes translations); `dxil_tests.rs` does not exist here (only
  `dxil.rs` and `emit/valu_tests.rs`), so write the Linux DXIL-shape test and its
  predicate helper; the reference's OEQ-count test cannot detect a missing
  `max_min`/`med3` early return (remove it and both sides are identical), and
  neither can foxhound's valu test — hang the sabotage on the new DXIL-shape test
  (`minmax.rs:31`, `med3 :57`); port foxhound's 169-case `host_forms` (13 bodies,
  ±1e-30/±1e-40) into `valu_tests.rs` (ours `:2338` has 14 bodies/100 cases; the
  file is `#[cfg(all(test, windows))]`, so a Windows NVIDIA rig only;
  `rdna_card() :2310`; it drives `TEST_RDNA`, not `set_host_nvidia`); add a pure
  dispatch test (RDNA wins over NVIDIA), never `host_float()`'s OnceLock in a
  parallel test; the offline tools need `set_host_nvidia` (`replay.rs:468-471`,
  `translate.rs:273-274`; ours defaults `set_host_rdna(true)` at `replay.rs:471`
  unless `=0`), so add `LVINUX_HOST_NVIDIA=1` there or warm/translate keys diverge
  from runtime; under Proton `vendor()` may not report 0x10DE (the reference relies
  on DXVK `dxgi.hideNvidiaGpu=False`, absent here) — expect
  `set_host_nvidia(false)` in the runbook.
- **Complementary exact pass: dakisback2 `3cc3b70` (a-leila, 2026-12-02)** — a
  vendor-independent, post-lowering bitcode pass inside FOLD that deletes zero-sign
  guards where a backward observability analysis proves no live consumer can see +0
  vs -0. Not a substitute for R1a (it cannot repair an approximate form; it only
  removes work from an exact one) and it subsumes SandBar `d3f93a2`'s square case;
  compose host_float+ZERO_SIGN (exact lowering) + this (strip unobservable guards).
  Runs for every host, no new switch: `is_oeq_zero` opt.rs:565, `legacy_mul_parts`
  :578, `max_min_parts` :648, `strip_zero_sign` :606, `legacy_mul_sign_only` :624,
  `legacy_mul_exact` :632, `compute_need_zero_sign` :956-1222 (16-iteration
  fixpoint, non-convergence = all true), applied in `simplify`
  :1482-1503/:1587-1712/:1856-1875. Measured there: -8,198 DXIL insts on the
  top-28 wave32 census (-2.71%), GPU busy -0.42..-1.28 ms/frame. Tiers: T0
  `LVINUX_HOST_RDNA=1 LVINUX_RDNA_FLOAT=15` probe (upper bound, do first); T1
  d3f93a2 forms in `lower.rs:4547-4577` (~10 lines, exact, small); T2 recognizers
  only (`legacy_mul_exact`/max_min exact cases, ~200 lines); T3 full pass (needs
  F_FINITE/F_NONZERO/F_NONNEG props; port the table verbatim — our `bounded()` is a
  range analysis, not a replacement). Cache safety automatic: build.rs hashes every
  `.rs` under src (:31-62). Falsifier: after T3, if d9978 loses <5% of its
  instructions or card time is within noise, the lever is dead here.

**R1b. foxhound PR 381 — native DXIL `v_bfe_*` and integer min/max/min3/max3/med3.**
- Fork `lvinux-shader/src/emit/lower.rs` @@10678, @@10691, @@10796. Ours expands
  `bfe` into ~12 ops (`lower.rs:4425`) and int min/max into compare+select
  (`:11615`, `:11735`).
- Measured (fork, RTX 3060 12 GB): frame 59-60 -> 50.5-53.2 ms (16.6 -> 18.8-19.8
  fps), GPU wait 14-20 -> 3.9-5.8 ms. Called the highest expected effect of any PR;
  pure translator change; its tests port with the code.
- **a-shader-rt: exclude for d9978** — no `bfe` in it (`and …,31` = 0) and int
  min/max is 1.3% of d9978 / 2.2% of f22a, so the 15% does not transfer to our heavy
  dispatch; keep only as a general translator cleanup.

**R1c. xmem DOM_LOADS shader-optimizer pass — the only main-tree idea aimed at
d9978.** xmem `emit/bitcode/opt.rs:29,67,73` (bit 128; DEFAULT excludes it; README
`LVINUX_SHADER_OPT=63`, 191 adds it); ours `emit/bitcode/opt.rs:54-88` (bits
DEAD..BARRIERS, MODULE 415, ALL 511, DEFAULT 447; next free bit 512; reader
`emit/mod.rs:468`, cache fingerprint `:578`). Idea: reuse raw SRV loads across
dominated blocks — exactly the raymarch dispatch's access pattern. Unmeasured in
xmem (their analogous WIDE pass measured 0 on RX 7900 XTX; DOM_LOADS left opt-in
"until replay timings are available"). Unproven; cheap to implement behind a bit and
A/B on d9978.

**R1d. d9978 compute-side levers (a-revictory web research).** d9978 has no RayQuery
intrinsics, so RayQuery/SER/OMM/payload advice cannot move it (at most the 14 lifted
programs, whose next largest pass is 24.8 ms). Scale: halving the 445 ms takes
594 -> 372 ms (1.7 -> 2.7 fps); removing it 149 ms (6.7 fps).

**int8/DP4A and CUDA - refuted for d9978 (a-rt-tech, 2026-12-02, one
premise corrected).** DP4A is accelerated on this part (local vulkaninfo:
`integerDotProduct4x8BitPacked{Signed,Unsigned,MixedSignedness}Accelerated =
true`; DXIL `Dot4AddI8Packed` -> dxil-spirv `OpSDotKHR`/`OpUDotKHR` under
`shader_i8_dot_enabled` -> vkd3d's `SPV_KHR_integer_dot_product`,
`device.c:10115`), but its realistic ceiling is ~2.4x FP32 MAC (Blackwell
bench: 30.9 Tiops IMAD vs 51.4 Tflops FMAD), and d9978 is float and
texture-bound (87 texture ops, no integer dot, no matrix shape): int8
quantisation changes results and cannot move 87 texture reads. CUDA interop
*does* exist on Windows for Direct3D[11-12] (NVIDIA CUDA programming guide,
fetched - the agent's "D3D11-only" was wrong), but under Proton the title's
device is vkd3d-proton over Vulkan and Wine's nvcuda relay does not expose
the Linux driver's DirectX interop; vkd3d's only cubin door
(`VK_NVX_binary_import`) launches vkd3d-owned resources per dispatch, not the
title's pass. Bottom line: a custom CUDA int8 raymarch kernel is neither
injectable nor faster here. Also refuted for d9978: SER/OMM (ray-generation
features; would need a DispatchRays rewrite for at most 24.8 ms) and DLSS 4.5
Ray Reconstruction (needs engine guide data, not a drop-in accelerator).
- **Loop unrolling — resolved (a-foxhound): our emitter does not unroll.** The
  translator emits DXIL directly (`emit/bitcode.rs`), with no unroll pass and no
  `!llvm.loop` metadata in any of the three dumps; the duplication the whitepaper
  warns about is already in the console binary. d9978's hot loop (header 466, 32
  phis, latch 1447) carries 30 duplicated block groups (129/103/68/67 insts) and a
  fivefold 86-instruction chain; the native 159-instruction sequence at 0x4b8
  recurs at 0x818 with 10 diff instructions. A `[loop]` attribute cannot re-roll
  that; its only effect is against further driver unrolling. Zero-code A/B:
  `VKD3D_SHADER_QUIRKS` with `FORCE_LOOP` (vkd3d sets dxil-spirv
  `branch_control.force_loop`, `dxil.c:732-740`, becoming SPIR-V `LoopControl
  DontUnroll`): `c30b5d2a2e27d37a FORCE_LOOP` (d9978's container fnv1-64; dd24
  `b45c856bd1a20e22`, f22a `f18fceeb4ac343b0`) or `0 ffffffffffffffff FORCE_LOOP`.
  Verify with `PROTON_LOG=1 VKD3D_DEBUG=info` ("Adding shader quirks") and
  `VKD3D_SHADER_DUMP_PATH` + spirv-dis. The emitter `[loop]` is the durable Windows
  fix but inert under Proton: vkd3d never enables dxil-spirv's
  `use_shader_metadata` (0 hits in `55a2e43`; `dxil_converter.cpp:8713` gates it).
  Site if ever needed: latch terminator `bitcode.rs:1285`, latches `:627-737`,
  kind list `:1190-1212`; missing a distinct-node record and a
  METADATA_ATTACHMENT subblock.
- **Workgroup shape and ordering.** Compute groups 8x8 or larger, a multiple of the
  32-thread NVIDIA wave; reorder thread groups for memory coherency; minimise live
  state. Occupancy check (a-shader-rt, this host's CUDA 13.5 query + Blackwell guide
  §1.4.1.1): 8x8x1 = 2 warps; 24 blocks/SM = 48 warps = 1,536 threads/SM iff
  regs/thread <=42 (65,536/1,536) and LDS <=4.17 KiB (ours 2,048 B). A full-screen
  320x180 grid = 57,600 blocks = 115,200 warps = exactly 50.0 waves, 8.90 ms/wave at
  445 ms; registers shift it (48 regs -> 21 blocks/57.1 waves, 64 -> 16/75, 96 ->
  10/120). **Reshape buys no occupancy**: threads/SM = 65,536/R at any block shape,
  and 8x16/16x8 (4 warps) is 12 blocks/SM = the same 1,536 threads and 50.0 waves —
  do not spend an A/B on the shape alone. The static 8,245-op body is 0.95 G
  warp-instructions = 1.97 ms at peak issue (0.482 T warp-instr/s), so 445 ms is
  **226x** that; x51 loop steps is 100 ms (4.4x). So d9978 is **stall-bound**
  (dependent texture loads; the only `s_barrier` is in the prologue), not
  issue-bound. The ISA now bounds the register count (a-shader-rt: the gather
  writes v[111:114], so >=115 VGPRs/thread), which puts 8x8x1 at ~8 blocks/SM =
  512 threads = 16 warps = 33% of 1,536 — occupancy is part of the stall, see the
  anatomy bullet below. The 445 ms row itself is a pipeline bind-to-bind window
  (H4), so settle its attribution before optimizing.
- **d9978 stall anatomy (a-shader-rt, from the dumps)** — 99 image ops, all
  divergent, single `@main`: 40 `gather4_lz` (one dmask per channel), 31
  `sample_lz` (22 2D, 7 2D_ARRAY, 2 1D), 3 `sample_l`, 16 `image_load` (14 2D, 2
  2D_ARRAY), 9 `image_store`; 88 2D / 9 2D_ARRAY / 2 1D; no barrier in the hot
  region. Loop 1 (up to 24 steps, `s_cmp_gt_u32 s52,24` at 0x7d8) takes its step
  offsets from a uniform constant table (`s_load_dwordx2` 0x508/0x868; the DXIL's
  `@code[4592 x i32]` at D:752/:756), so each address is independent of the
  previous load — only exit/hit is loop-carried; at most 1 image + 1 global in
  flight. Loop 2 is two iterations with a 2-deep chain (load -> classify -> two
  loads). The gather block is 40 `gather4_lz` = 7 singles + 11 triples (the
  earlier "ten groups of (1 + 3)" was 40/4, not a group count): six
  unconditional quartets (a single + a triple), five triples guarded by
  `s_cbranch_execz` 0x14dc, and a final single dmask 0x8 at 0x2934. A quartet is
  one gather -> full `vmcnt(0)` -> arithmetic -> a three-gather tail, so at most
  3 gathers in flight and six full-latency exposures per thread. The trio reads
  only the coordinates and descriptor SGPRs, never the quartet's result, so it
  does not depend on the wait. Ranked: **H1 register-bound
  occupancy** (>=115 VGPRs -> 16 warps -> 16-48 in-flight chains instead of
  48-144; falsifier: Nsight `launch__registers_per_thread` and `sm__warps_active`;
  <=42 regs or >=24 warps kills it); **H2 serialized gathers** (four at one
  coordinate split 1+3 by a full wait; an emit-side reorder is the only test —
  2026-12-06 disk check: in the ctl IR all 18/18 tails are data-independent of
  the quartet head, every quartet has 21-72 IR lines of headroom before the
  head's first consumer, and the gathers are `nounwind readonly`, so the motion
  is legal and bit-exact; `scope/d9978-latency.md` §Q3);
  **H3 loop-carried control depth** (trip count on 0x7d8); **H4 attribution
  gate — settled as far as disk allows (a-shader-rt)**: the row is a within-list
  GPU interval, opened at the PSO's first bind and closed at the next distinct
  pipeline's first bind or list end (`host.rs:12297-12309`, `cardmeter.rs:191-227`),
  so queue/CPU-gap inflation is excluded; this run is card-bound (frame 592.5 ms,
  lists 585.4 ms, the d9978 segment 97.7% of its list), and the same row grew
  28.6x inside one run (16.07 -> 459.53 µs/binding over seven 256-frame windows)
  while the other 265 pipelines stayed ~11 ms. Residual open split: dispatch vs
  un-stamped inline work in the segment, and the dispatch count ("1.0 bindings"
  is PSO first-binds per list, not dispatches). Minimal capture is release
  `LVINUX_CARD_TIME=1 LVINUX_CARD_TIME_EVERY=1`; read the by-title-pipeline
  line and expect `dispatches <ms> (<n> calls) [compute d9978…]` — ≈445 ms
  confirms H1/H2/H3, tens of ms moves the target to un-stamped segment work.
  The 320x180x1 grid is arithmetic (2560/8 x 1440/8), not measured; only a diag
  `dispatch xxyxz` note or a record capture would confirm it; **H5 EXEC
  divergence** (`s_cbranch_execz`; threads-vs-warps active gap); **H6
  descriptor-heap indirection** (57 `createHandleFromHeap` + 57 `rawBufferLoad`
  sites, all uniform `(cb0 + K) >> 5`, collapsing to 48 distinct descriptors —
  the native's 48 large loads, so no multiplier in fetch count. The earlier
  "loop copy D:301-303" reading is refuted: that sequence is prologue, its
  repeats at L2047-2049/L2366-2368 are outside every loop, and the hot loop's
  handle is created at L105-107 before it — the loop's rawBufferLoads are
  L1075/L1594 at byte 0x38, matching native `s_buffer_load_dword s2,[72:75]`;
  `scope/d9978-latency.md`, 2026-12-06). Order: H4 first, then
  H1 > H2 > H3 > H5 > H6.
- **Title-side simplification** (screen-space data from previous frames, simplify
  secondary shading, dynamic branching, terminate rays on first hit): potentially
  large, changes the picture — route through the R0a preset, not lifted-code rewrites.
- **SM 6.6 payload access qualifiers**: ~0 here (no ray payloads in d9978); small for
  the RQ programs.
- **vkd3d-proton version depends on the runner** (a-revictory + a-sync): the
  installed **Experimental** `experimental-11.0-20261112` bundles 3.2.0
  (`2576c0b4`; version file + `d3d12core.dll` string). Faugus's stored default is
  **Proton-CachyOS Latest** (`~/.config/faugus-launcher/config.json:9`; stock
  vkd3d **3.1.0**, `0bb64c5`, meson 3.1.0), but the Dec 1 runs actually used the
  `Proton-CachyOS-vkd3dm` overlay — same proton script/version, vkd3d **3.2.0
  debug** DLLs (mtime 11-30) — as the prefix's `config_info` shows. So the
  594.4 ms baseline ran 3.2.0; a future arm on stock Latest would be 3.1.0.
  The 3.2-only change is descriptor-heap **default-on** with its
  `no_descriptor_heap` opt-out (`config_flag_decl.h:64`, `device.c:145`, flip
  `de580e75`); SM 6.9/SER (five feature bits; `device.c:9984-9991`), DXR 1.2 OMM
  (`device.c:99,1877,9126`; `dxr12` is dead) and RTAS batching
  (`command.c:21562-21582`) are automatic in 3.1 too. On stock 3.1 the descriptor
  heap is opt-in and the `no_descriptor_heap` env does not exist, so the earlier
  A/B (`docs/linux-proton.md:298-303`) needs a runner label before it is quoted.
  None of it moves a no-RQ compute dispatch; our translator caps at SM 6.6
  (`emit/host.rs:240,264`), and `hwrt.rs` has no OMM path. RTAS batching cannot cut
  R8's 75,283 ms host-side prep — that is `clamp_ib` (`hwrt.rs:3638`) and
  `copy_vb` (`:3662`) before the call, and our wave batching (`:2784-2797`)
  already coalesces each wave; `extra_rtas_sync` would make it worse. Doc label:
  `docs/linux-proton.md:82` says 20261123b; the installed `version` file reads
  20261112.
- **`VKD3D_CONFIG=force_static_cbv`**: vkd3d-proton's README calls it an "unsafe speed
  hack on NVIDIA, may or may not give a significant uplift"; one cheap A/B, but it is
  descriptor/CPU-side — expect 0 GPU ms on d9978.
- **Not applicable to d9978 (measured/known)**: ray-query vs ray-pipeline within ~3%
  on NVIDIA; SER 11-24% needs hit objects/`ReorderThread` (unavailable to inline
  RayQuery); OMM needs DXR 1.2 plus title OMM data; RTAS batching helps RT frames, not
  a no-RQ compute dispatch; NVIDIA Linux driver knobs do nothing here
  (`__GL_SHADER_DISK_CACHE*` is OpenGL-only; DXR flags default since vkd3d-proton
  2.11). Public baseline: RT-on ~9-10 fps native 1440p on an RTX 5070 vs 17-18 RT-off
  — our 4.8-6.7 in heavier scenes is consistent; no public RT-on fix exists.

### R2. Copy/fetch path items
**R2a. Indirect-batch heap reads (mandy #2).**
- Their `gpu/src/draw.rs:870-899` (`stores_declared`, `heap_reads_declared`),
  findings:1607-1630: 928 -> 175-186 clamp passes/frame, **card -3.67+-0.43 ms**,
  frame -2.11+-0.69. Needs a per-shader "stores only through bound views" analysis;
  ours has stages 0-3 (`draw.rs:564-600`) but no `stores_bound`/`stores_past_views`.
- Card-bound run => the card saving is the number that shows. PR #2868 is the
  concrete implementation (draft): a stage that only reads heap-loaded views keeps
  the indirect batch open when `stores_bound` proves every store goes through a
  bound declared view; RTX 3090: 603 clamp passes/frame = 2.34 ms card (the
  costliest entry), A/B 928 -> 175-186 passes. Ours sets `LVINUX_INDIRECT_BATCH=2`
  (`play.rs:70`); mandy's numbers are mode 4.

**R2b. Relay fetch path (a-sync).**
- a-sync's conclusion: CPU-side waits are measured neutral; the 15-17% must be GPU
  work the meter does not attribute, and the one per-frame list the relay adds is
  untimed: the fetch (`host.rs:9277-9313`; cardmeter has only Sync/Check/Lists,
  `cardmeter.rs:33-47`).
- **First: add `Kind::Fetch` timing (zero risk; the falsifier for the rest).**
  Also check the printed list count: `cardmeter.rs:196-202` returns `Span::NONE`
  when the ring is near full, so the 1.17 frame/card ratio could be partly an
  artefact. a-sync's closing condition: if the fetch is <1 ms/frame and the count
  is complete, stop — the residual is inter-list GPU bubbles outside the submission
  path, and total recovery there is 1-4 ms, not 20.
- Corroboration (a-sync, VKtory's vkd3d fork): a controlled placed-buffer fork that
  removed copies measured *worse* fps (15 -> 7.5, inconclusive on memory headroom),
  and their own frame split puts copies/copy-back as the visible cost, not per-call
  translation. Supports the fetch target, against submission-path theories.
- a-sync part 2: do not treat the vkd3d layer as the 15-17%. Our own A/B closed the
  descriptor-heap question — `VKD3D_CONFIG=no_descriptor_heap` fixed the
  chase-cutscene Xid 31 4/4 and "the frame rate did not drop measurably"
  (`docs/linux-proton.md:298-303`), and our shaders are exactly the SM 6.6
  `ResourceDescriptorHeap` pattern that path serves (`emit/mod.rs:17`,
  `streamline.rs:972`). Public NVIDIA same-GPU numbers: vkd3d#1922 reports "up to
  30% loss vs DX12 depending on title"; TechPowerUp shows Windows 5-9% ahead (whole
  stack changes) — a plausible band, not a number for our title. The wall is the
  twin-copy memory model; the Wine view-tree patch is the only untested stack lever
  with a measured win (R11).
- Then, in order:
  1. Fetch destination heap WRITE_BACK -> READBACK (`host.rs:18166-18174`
     `fetch_buffer`, `18200-18208` CUSTOM/`CPU_PAGE_PROPERTY_WRITE_BACK`; 630
     pieces/40 MB a frame, `host.rs:4525`; relay stood 18 of a 57 ms frame on fetches,
     `:4079-4083`; moving the fetch to the copy queue was neutral => bandwidth-bound;
     uncached READBACK can save a 2-4x snoop penalty, ~3-10 ms). A/B 60 s; win iff
     frame and fetch ms drop together; watch settles at the 256 cap.
  2. Relay fetch guard (jaxe/eikkapine `host/fetchguard.rs:1-30`, `host.rs:5454-5457`):
     a submission that writes a copy makes the drawing queue wait card-side for an
     in-flight copy-queue fetch; their test caught the race 12/12 without it and
     issue #376 reports RDNA2 device resets with relay on. Ours only detects
     (`host/torn.rs`, `LVINUX_FETCH_CHECK=1`, off). Only relevant with
     `LVINUX_RELAY=2 LVINUX_RELAY_COPY=1`; stability, not fps.
  3. Smaller compare/fetch pieces: 16 KiB, or 4 KiB sub-piece flags, instead of
     64 KiB (`shadow.rs:2460` PIECE; coupled `host.rs:4232,4262-4264,4122`,
     `shadow.rs:580`; `land.rs:635` already diffs at 4 KiB and `land.rs:177-197`
     prints X, the changed MB/frame). a-sync: `lazy.rs:4-7` measured 2.2 GB of
     compares for 2.6 MB written; up to ~4x fewer fetch bytes possible. a-mem: the
     compare flags a piece (`host.rs:4315-4316`) and the relay fetches all 64 KiB,
     310.9 MB/frame, while landing then reads ~622 MB (2x) — if X ~ 80 MB, ~230 MB
     PCIe and ~460 MB of land compares (~20-45 ms thread time) leave the frame. The
     merge is byte-identical (a superset of pages is fetched; the same differ
     decides). At 16 KiB the eight-loads-at-once path survives
     (`host.rs:4270-4296`), at 4 KiB it does not; 4x compare groups/hash slots.
     Test: one run to read X; if X < 150 MB, change PIECE and re-run the same shot
     (fetch MB ~ rounded X, merge ms down, pixels identical).
  3. `LVINUX_LAND_SKIP=1` by default (`land.rs:67-72`): pieces an earlier fetch
     already brought are re-fetched/re-merged; effect = the `HAD_BYTES` the counters
     print (`land.rs:186-196`); reject if <5 MB/frame.
  4. Coalesce contiguous flagged pieces into one CopyBufferRegion (630 copies
     measured; 1-3 ms if command-bound, 0 if bandwidth-bound).

**R2c. Hardware-RT copy-back gate (mandy PR #2972).** Our tree forces full
shader-write copy-back under hardware RT: `shadow.rs:4471-4473` makes `wc_no_back()`
false whenever `hwrt::requested()`, so `LVINUX_WC_NO_BACK=1` (`play.rs:81`) is
ignored and every shader write is landed. Mandy's port measured the forced copy-back
at **30-45 ms/frame** and it "stretched and flickered textures" on a 6 fps rig (same
150-170 ms class as ours); our own `host.rs:6048` records copy-back waits at "some
30 ms of a 130 ms frame". Check first, no code change: the 5 s line
"{back_ms} copying back {back_mb} MB" (`host.rs:16830`, counters `:16367`), and
`LVINUX_UNIFIED_STATS=1` for the per-class split (`shadow.rs:4173`). If tens of ms,
A/B dropping the `!hwrt` gate (their `LEONIDA_HW_RT_COPY_BACK=1` is the opt-out);
watch for the stretched/flickered-texture artifact. Note: the PR ports upstream
trustno1-coder #3706, i.e. it deliberately diverges from the code we carry — A/B on
our own run.
- a-shader-rt: the class list already exists (`unified_back`, `shadow.rs:4053-4080`)
  and is short-circuited under HW RT at `:4059-4064`, with `wc_no_back` forced off
  at `:4471-4473`; the per-class stats are `CLASS_BYTES` (`:4044-4047`), printed on
  the frame-rate line (`:4154`). First step is a measurement, not code: if the heavy
  shot copies back few MB, the lever is small. Then bisect classes and keep only
  what DXR lighting reads; risk: stale title reads (exposure, `:4510-4518`) and the
  blink return — falsified if the 1,000-frame blink count is not 0.

**R2d. Driver background shader work policy (mandy PR #2847).** Ours is
all-or-nothing `LVINUX_D3D12_BACKGROUND=0` (`host.rs:1837-1854`; `play.rs` does not
set it), and our own `host.rs:1840-1843` records run 54: **1,000-1,200 ms/frame
while those threads ran vs 830-950 ms after they stopped**. The PR's "world" policy
turns that work off while the world is drawn and allows it in menus/loading, still
finishing over sessions (RTX 3080: 24.4-25.2 -> 26.4-27.2 fps while they ran;
within-run A/B 38.1 vs 39.6 ms, card work unchanged). Test today with
`LVINUX_D3D12_BACKGROUND=0`; if it pays, port the policy rather than permanent off
(permanent off defers the compile to draw time).

**R2e. Turn land capture on and size its ring (a-mem; zero code, one A/B run).**
`LVINUX_LAND_CAPTURE=1` (off; `host.rs:4072-4097`; `LVINUX_LAND_CAPTURE_MB=128`,
a plan may take an eighth; capture skip `host.rs:9162-9170`, slots `:8637`, compare
mode 4 `:4321-4344`). The compare writes differing pieces into the flight's own
PC-visible slot inside its submission, so the relay merges without the second trip:
the fetch list empties and its wait disappears. Effect: up to 36.9 ms of landing
wait (26 waits/frame, `host.rs:9322-9325`) and the captured share of 310.9 MB of
copy-queue work leave the frame; `host.rs:4079-4080` recorded 18 ms of a 57 ms
frame in that wait (run behind-1). 128 MB = 2,045 slots but 255 per plan; our 5,103
pieces / 26 landings ~ 196, so most fit; 512 MB covers the tail (with R2f the
default covers all). Risk: capture does one write of the same bytes where compare +
fetch did a read and a write — parity on the RTX 3080 bench (`indirect.rs:1189-1200`),
one trip instead of two; needs relay (default on). Test: one run,
`LVINUX_LAND_CAPTURE=1 LVINUX_LAND_CAPTURE_MB=512`; fetch pieces/waits -> 0,
pixels identical. **Contested:** a-sync calls land capture dead in this regime —
the wait it removes overlaps the card (card clock "nothing of ours queued" ~0 ms),
so it may save no frame time here; 36.9 ms is the author's run, not ours. One A/B
run decides; do not schedule on the author's number alone.

**R2g. SHORT send runs 256 -> 1024 — only if the split says recording costs.**
`host/send.rs:31,34-42` (SHORT = 256; 82,204 joined dirty ranges/frame, 416 B
average; runs >256 B are their own CopyBufferRegion, <=256 B go as (offset,value)
pairs through one scatter dispatch per copy, `send.rs:63-75`). A/B bounded by
SPLIT[4], printed every build at `host.rs:13447-13477`; if it is under ~2 ms, drop
this item. Risk: pairs are 8 B per 4 B (send ring 2x for converted runs),
dword-multiple runs only, scatter chunk limit 64x65,535 words. Test: one run with
LVINUX_SUBMIT_SPLIT unset; if SPLIT[4] is material, A/B SHORT=1024 (field falls,
fetch bytes/waits and pixels unchanged).

### R3. SandBar memory model — port in phases (biggest CPU/VRAM structural work)
`docs/memory.md` is the design; measured 21.7-22.7 -> 26.0 fps median, 1% low ~10 ->
14.7, ~700 MB less VRAM (RTX 3080 10 GB, Ryzen 9 7900X3D, Series S, 1280x720, no RT).
That setup was partly CPU-paced; ours is card-paced. Structural reference for dropping
the twin copies: `lowtide-vi` (a-sync inspected): "every piece of data lives in RAM or
on the GPU, never in both"; `src/graphics/src/host/memory.cpp:91`
`OpenExistingHeapFromFileMapping`.
- **Gates verified green on this machine (a-mem, 2026-12-02)**: vulkaninfo shows one
  DEVICE_LOCAL heap (vkd3d's ReBAR topology test passes, `resource.c:11044-11066`) and
  `memoryTypes[4]` = DEVICE_LOCAL|HOST_VISIBLE|HOST_COHERENT, the type vkd3d requests
  for `HEAP_TYPE_GPU_UPLOAD` (`memory.c:820-822`); `VK_EXT_external_memory_host` rev 1
  is exposed. vkd3d-proton reports `D3D12_OPTIONS16.GPUUploadHeapSupported`
  (`device.c:9588-9591`) and implements `OpenExistingHeapFromAddress1`
  (`device.c:7554-7601`; gate `heap.c:287-293`, `memory.c:1226-1236,1599-1601`).
  Caps are not the blocker — **placement** is (see R3f).
- **R3a. Enable existing pieces (zero code, do first)**: `LVINUX_HEAP_HOOKS=1` +
  `LVINUX_COMING_AT_SUBMIT=1` + `SUBMIT_FRAMES=2`/`DEPTH=128` (not with
  SUBMIT_SPLIT) + `LVINUX_PROCMEM_WALK=0` (now our default too, as in sandbar —
  their memory walk outlasted its 5 s interval) +
  `LVINUX_WINDOW_KB=256` with `LVINUX_WINDOW_TAILS=1` (ours 4 MiB grid, tails off;
  theirs 24.7-25.6 vs 22.7-23.9 fps, ~1 GB less VRAM, arena refreshes 15.7 vs 23-25 ms
  — that run also had STREAM_BOUND, so treat as joint). `LVINUX_GPU_RO_SKIP` already
  on. Measure: heap sync ms, present wait, card idle, refresh/copies line.
- **R3b. STREAM_BOUND (smallest port, no D3D12 gate, works under Wine) — premise
  corrected (a-mem)**: it does **not** touch the 9.3 ms texture-refresh line
  (`texture::REFRESH_WAITS`, `host.rs:16419-16425`). It shrinks the loose windows
  outside buffer objects; the lines that move are `copystat.rs:1769` (refresh
  count/bytes) and `host.rs:13521/:13562` (FRONT/AMONG copying), sized by
  `copystat.rs:1401` (window MB). Sandbar feature at `shadow.rs:9125-9161` +
  `draw.rs:1764/:3421`, index `texture.rs:1167-1204/:3624` (commit `e414204`; play
  defaults `9de6e35`; the `:9594-9607/:9698` lines are its current `window()`/
  `tails()`). Port plan: P1 live texture index in `texture.rs` (LIVE BTreeSet
  `(start, resource)` + map; `live_add` after `:3311`, `live_remove` in `forget`
  `:1144`, sole caller `resource.rs:5324`; `next_texture_after`/`next_after`);
  P2 `shadow.rs find_stream` after `find` `:8848`, with two deltas from sandbar
  (`asked_for!` so `LVINUX_AB` can flip it; a `window() >= WINDOW` guard so the
  4 MiB grid cannot regress); P3 the two swaps `draw.rs:1762/:3392`; P4 play
  SETTINGS `WINDOW_KB=256`/`TAILS=1`/`STREAM_BOUND=1`; P5 diagnostics counters.
  Marginal over R3a: the sandbar 24.7-25.6 vs 22.7-23.9 is all three switches
  against old 4 MiB/no-tails defaults (`docs/memory.md:211-236`), not this feature
  alone; inert with `LVINUX_WINDOW_GROW` (`:9587`). Risks: stale entries (placed
  textures unmapped while the resource lives, `resource.rs:5184-5188`, sweep
  `:3489-3517`) truncate in the bad direction; a stream crossing the next texture
  reproduces the "triangles to origin / no normals" failure (`reach` doc
  `shadow.rs:9233-9239` records a 1.1 MB block 128 KiB below the line, offsets to
  2.4 MB) — the first run must confirm the layout. Verify: `copystat.rs:1769`
  refreshes MB, `copystat.rs:1401` window MB, `host.rs:13521/:13562` copying ms,
  and the 9.3 ms line must NOT move. A/B: diag build, both arms
  `WINDOW_KB=256 TAILS=1`, `STREAM_BOUND=0` vs `=1`, interleaved; not `lvinux play`
  (it clears unlisted LVINUX_* until P4). Sabotage: `next_after`'s range start
  `(address,0)` must fail the same-address test; dropping `.max(64<<10)` must fail
  the reach test; forcing bound = cell+reach must return the control's counters or
  the measurement is not sensitive.
- **R3c. In-place title memory — already in our tree, off (a-mem correction)**:
  `crates/lvinux-gpu/src/inplace.rs:65-140` (`LVINUX_INPLACE=1` private windows,
  `LVINUX_INPLACE_VIEW=1` view memory; inventory `docs/copy-bridges.md:1-30`;
  callers `port.rs:210-249`, `land.rs:653`; the same file is in Whiplash). Off by
  default; vkd3d-proton implements `OpenExistingHeapFromAddress1` (gates green
  above), so the structural attack on our 310.9 MB fetch / 36.9 ms waits is a
  **zero-code A/B**. Stage map (a-mem pre-flight): `LVINUX_INPLACE=1` = private
  windows; `=2` = + title buffers (out of this A/B — requires late submissions off,
  skipped with `CARD_BUFFERS_MIN_KB=64`/`CARD_ALL`, `inplace.rs:66-70`);
  `LVINUX_INPLACE_VIEW=1` = page-pool/view windows, only through `place_fallback`
  (`:459-476`). The relay interlock `:77-84` belongs to `INPLACE=2`; the view path
  declares its placed copies' shader writes, so it is relay-safe by construction
  (`:100-104`, `host.rs:1699-1707`).
  Run via the launcher's `-More` (`scripts/play-foxhound.ps1:73-77/:270-274`);
  `lvinux play` clears unlisted `LVINUX_*` (`play.rs:163-190`). Arms: control
  `INPLACE=0`, A `INPLACE=1`, B `INPLACE_VIEW=1`; keep `INPLACE_MB=4096`, no
  `INPLACE_PROBE`, relay on. Engagement: `memory separation:` startup lines
  (`host.rs:1671-1680`, `:1699-1707`) and the 5 s `memory placement:` tail
  `directly backed copies …` (`residency.rs:670-735`, call `host.rs:16332`);
  refusals read `host unavailable` (no ID3D12Device13, `inplace.rs:315-321`),
  `not openable`, `cap`. Measure (diag): `host copies in the card's memory …
  fetched … more waits` (`host.rs:16794-16804`), bus bytes top-8
  (`host/traffic.rs:53-70`), `copies per frame … refreshes` (`copystat.rs:1769`),
  `new card memory waited` (`host.rs:441-448`); fps and GPU time decide, not
  fetch MB alone. Risks: title VirtualFree/VirtualProtect on a standing heap
  fails error 87 (`inplace.rs:35-37`, `:86-89`; hook `:500-515`,
  `shadow.rs:8774-8795`); a refresh/compare/hash reaching a placed copy = device
  removal (guards `shadow.rs:6089…7046`); vkd3d falls back silently without
  `VK_EXT_external_memory_host` (present here per `vulkaninfo`); each window
  opens its own heap (256 MiB ≈ 70 ms, `inplace.rs:213-228`); placed windows are
  serial bus reads with the card 100% busy. Falsifier: no `directly backed` line,
  fetched MB/waits do not fall in both A/B pairs, or any device-lost /
  E_INVALIDARG / error-87. Zero-code sensitivity arm: `INPLACE=1 INPLACE_MB=0`
  must return every counter to control with `cap` refusals. Only if stage 1 wins
  do we need sandbar's 2,682-line `inplace.rs` work; our `mem_class`
  (`shadow.rs:4053-4095`) already names read-back memory.
- **R3d. Pool mirror, upload half only** (`POOL_MIRROR=1277`; sandbar
  `arena/mirror.rs` 2,295 lines + `host/arena_uploads.rs` 572; no gate). **Do not take
  `POOL_BACK=0`**: with HW RT, leaving WC shader writes on the card broke DXR lighting
  (our `WC_NO_BACK` is `!hwrt`, `shadow.rs:4468-4473`; foxhound `docs/findings.md:148`).
- **R3e. Arena upload-on-write** (`ARENA_UPLOAD=1`, sandbar `arena.rs`): 14-19 ->
  3-4.5 MB/frame copied on their box; our total send is 34.2 MB, so the ceiling is
  small; under Proton the open question is whether DirectStorage's writes are visible.
- **R3f. Card pools / card fills — do not port.** Linux gate passes for the cap but
  not placement: `vkMapMemory` picks the VA (high, above 2^40 — the same failure
  sandbar reports without `/HIGHENTROPYVA:NO`) and D3D12 has no API to place a heap's
  CPU VA. `CARD_FILLS` also moves CPU reads onto the card — the wrong direction in a
  card-bound frame. Revisit only if the `LVINUX_WC_BAR` flicker is explained.
- **NO_GUARDS last**: sandbar `watch.rs:4047-4054` (title guard waits 22 -> 0.1 ms)
  but their own note says alone it broke the frame; our card-bound title runs ahead,
  so those waits are not the wall.

### R4. Smaller card/VRAM items
- **foxhound PR 287 — per-frame blind-hash dedupe.** Ours `Last` without `blind_frame`
  (`texture.rs:182`), refresh `:2296`, `found_blind` `:2367`. Measured (8 GB, 1440p,
  FSR 3 2x): refreshes 20.7 -> 10.6 ms, submitting 56.9 -> 48.4 ms, frame 63.5 ->
  57.1 ms (+11.5% fps), GPU idle -37%.
- **foxhound PR 404 — async card_steps recording.** Ours records synchronously in
  `take_steps` (`host/card_steps.rs:1640`). Measured RTX 3070: card_steps -37% p50 /
  -33% p90, submitting thread -4.5 ms (-11%).
- **mandy #3 lists' scratch in card memory** (their `host.rs:2765-2790`): card
  -1.70+-0.41, frame -0.91+-0.63. Ours upload memory (`host.rs:12583,12608`); mapped
  card buffers exist (`host.rs:18263-18300`, `LVINUX_WC_BAR`) — same flicker risk.
- **mandy #4 4 KiB changed-block sends** (their `shadow.rs:2973`): card -1.84+-0.32,
  submit -1.87+-0.31. Ours dword `send_changed` off (`shadow.rs:4618`), 4 KiB compare
  only on landing (`shadow.rs:7632`).
- **mandy #5 alias views read in place** (their `texture.rs:296-324`): card -1.31/-1.73 ms
  after enabling alias-direct (ours off, see table).
- **mandy #6 / xmem PR #110 small-buffer pools**: buffer creation 238 -> 14.5 ms/s,
  frame -1.5+-1.1 (mandy); xmem: 2,986 buffers in 81 heaps = 324 MB vs ~750 MB
  committed, no fps claim, VRAM headroom only. Ours commits per buffer
  (`host.rs:18362`) and pools whole power-of-two chunks (`host.rs:12545-12570`).
- **mandy #7 indexed heap spans** (their `draw.rs:1796,2315`): -1.6 ms (author -4.8
  walking). Check first — our span code (`host.rs:13678,14334`) is the refresh path.
- **foxhound PR 276+327 — VRAM fragmentation / structural holds**: ours fixed
  `SPARE_KEPT=64`, only `LVINUX_SPARE_SCALE=1` (`pool.rs:33-85`). Measured RTX 3070
  8 GB: hole-hit 59.4% -> 78.9%, zero spills.
- **ReVIctory DXGI local VRAM reservation** (clone `vram.rs:646-701`,
  `IDXGIAdapter3::SetVideoMemoryReservation` LOCAL): our adapter is held (`host.rs:66`,
  `:1940`), budgets read at `:18121`, log says "the layer reserves none" (`:18146`).
  VidMM minimum working set; unmeasured upstream; low risk, modest.
- **foxhound PR 397 — pipeline wait budget 500 -> 100 ms** (`pipeline/make.rs:552-562`)
  and **PR 387 — name scan 139.75 -> 14.81 ms** (`make.rs:90`): startup/compile stutters.
  a-shader-rt on an RTX 5070: removes 490 ms-2.5 s freezes at the first
  crash/explosion of a kind, <1 dropped draw/frame; zero code
  (`LVINUX_PIPELINE_WAIT_MS=100`), screen passes keep their 10 s.
- **Texture level store** (jaxe `texstore.rs:1-20`, off; 32 KiB prefix digest, 4 GiB
  kept): a slot whose memory was away waited 8.7 s on average to be shown; ours
  lacks the prefill by design (`texture.rs:1501`). Pop-in/streaming only, no frame
  time in a resident scene — act only if a scene streams.
- **Pipeline-library compaction fix — landed in our tree (a-revictory, verified)**:
  `rebuild()` used to pass an empty Rust slice as a non-null pointer;
  `CreatePipelineLibrary` refuses under Proton (`cache.c:2533-2534`), so "host
  pipeline library not rebuilt". Our fixes are in HEAD (`6ae4b202`): `d9377769`
  `null_when_empty` (`crates/lvinux-gpu/src/pipeline/library.rs:714`), `34ebdcaf`
  `compact()` above 1 GB (`:1453`, `compacts` `:1369`), `9f46c04c` dedup + writer
  lock; `trim()` `:478` releases mapped pages via `VirtualUnlock` (`:498`). jaxe's
  `:988-996`/`:558-570` are their revision's `Blob::of` empty-file test and
  load/trim reset. The 2026-11-29 run binary predates our 12-01 build, so old logs
  can still show the refusal.
- **NVIctory straight-line BVH node read — not in d9978 (a-shader-rt correction)**:
  their `emit/intersect.rs:305-331` reads the second 64 bytes of a 128-byte box node
  straight-line; ours splits it with a nested CondBr + 13 PHIs at `intersect.rs:435`
  (`bvh_second_words`; split `:449-495`, straight-line page fast path `:442-448`,
  `LVINUX_MEMORY_NEAR` branch). d9978's 3,393-line disasm has **zero** bvh ops
  (99 image ops), and its DXIL carries no 0xFF80/65408 node op — the split is in
  `f22a76fcb967ee59`, priced 20.76 ms in the same cardmeter table (5 sites
  `:1650/:4944/:7901/:11169/:13486`), so the realistic win is ~8.7 ms (~1.5% of a
  ~600 ms frame), not on the 445 ms dispatch. Port (only if f22a76 stays hot):
  `LVINUX_BVH_SECOND_STRAIGHT` off by default, `emit/mod.rs` `bvh_second_straight()`
  OnceLock, shape from NVIctory :305-331; tests in `emit::intersect_tests` (12),
  and `only_active_nodes_with_bounds_or_vertices_report_missing_pages` :675 may need
  its expected fault set updated; negative control: d9978 must stay 445.17 ms.
  Risks: their base is Marvisak on an RTX 5060 Ti, the per-node directory lookup
  differs, VGPR pressure is unknown, and the binding window is an upper bound.

### R5. CPU-side extras (only where bubbles exist under a busy card)
- `guard_ahead` batch guarding + **foxhound PR 291** (overlap with card_steps, dedupe
  copy-span scans, skip a lock): fork 20 ms guarding + 5 ms publishing per frame, all
  threads summed; ours per range (`watch.rs:1553`), spans merged (`host.rs:6303-6327`).
- **xmem barrier-call joining — real only at xmem `3d99785`, removed at its HEAD
  (a-mem verification)**: the hold/join implementation is
  `git show 3d99785:crates/lvinux-gpu/src/host/rec.rs`; a later commit (`2773fdf`)
  removed the hold path, so xmem HEAD's wrapper is inert (`asked == 0`). The doc
  numbers (replay5 joined 2,490 calls, 1,619 texture-state-after-upload + next
  aliasing, 2.4 ms of a 79.5 ms submit) belong to `3d99785`. Mechanism: `Held`
  copies barrier descriptors borrow-only (`ptr::read`, never AddRef);
  `barriers()` extends the held batch unless an incoming barrier names a resource
  already held (then records the batch first); `flush()` emits one
  `ResourceBarrier`; `Deref` flushes on any non-barrier list use (draws, copies,
  Close, Reset); `list7()` flushes before enhanced barriers. Hazards (verified
  against vkd3d-proton 3.2.0 `command.c:13655-13677`): vkd3d ends its batch on
  non-exact state chains, so holding two changes of one resource is safe but buys
  nothing — keep the same-resource flush; global UAV barriers name no resource and
  can be held; aliasing after upload joins via `pResourceAfter`. Never close or
  execute with barriers held; nothing crosses lists; add `Rec::discard()` before
  `Reset`; do not wrap the prelude or raw helper lists. Our mapping (the earlier
  `list.rs:847…` numbers were xmem's): barrier sites `list.rs:1284,1413,2166,2669,
  3965,4001,4010,4084`, `texture.rs:625,676,681,686,1086,1650`,
  `host.rs:11737,11768,12850`; `list7()` `host.rs:11179-11181` flushes before
  return; `barstat::rb` (`barstat.rs:70-95`) takes `&rec::Rec` with a new `rb_now`
  for raw lists (`host.rs:3175,8445,8684,12167,12170`, `gpudetile.rs:346,355`,
  compose tests); `HostList.list` `host.rs:2375` becomes `rec::Rec`, made at
  `host.rs:8041-8044`, `mod rec;` at `:7538`. No existing host path holds
  barriers, so the `Deref` wrapper is required. Switch `LVINUX_JOIN_BARRIERS`
  (`asked_for!`, off by default; `play` clears it). Invariant: a held descriptor's
  resources must already be kept (`HostList::keep` `:12925`, `states` `:11701`,
  `barrier_groups` `:3874,3916`); owned/manual barriers stay immediate. Tests:
  extract the rule as pure `repeats(held, next)` + `Pending { keys, any }` (`ask`
  returns true when the held batch must be recorded first; `take`); cases (one
  batch {A,B}; A then A flushes A first; empty ignored; after take a new batch),
  sabotage each (`repeats` always false -> the A-then-A case fails; `any` never
  set -> first/last fail; no clear on flush -> last fails). `Rec::new` needs a
  device, so the COM wiring cannot be unit-tested — say so. The same merge
  semantics are already exercised offline by `replay/edit.rs:64-140`, test
  `barriers_are_merged` `:649`, CLI `--merge-barriers`, log
  `replay/play.rs:2189`; `lvinux replay <capture> --merge-barriers --compare` is
  the correctness check. Saving: the only measured anchor is 2.4/79.5 ms = 3.0%
  of submit for 2,490 joins; if our ~15% overhead is of a ~45 ms frame that is
  ~0.2 ms/frame (~0.45%) — the old "~2-3 ms" presupposed a replay5-like call
  count we have not measured. Pre-check once with `LVINUX_BARRIER_STATS=1`:
  `barstat::log` (`barstat.rs:262-300`) prints `ResourceBarrier calls …` per frame
  and `host.rs:16416-16423` the texture refreshes; a few hundred calls/frame means
  a small ceiling. Verdict: joining is **complementary**, not a duplicate —
  `LVINUX_NARROW_BARRIERS`' four sub-modes (`host/place.rs:66-136`) decide what
  or whether to emit in place; joining decides when the decided calls reach
  D3D12, and no narrow mode touches the ensure_state+aliasing pattern that made
  1,619 of replay5's 2,490. Falsifier: the line `barrier calls per frame:
  {asked} asked for, {made} made of them` (`host.rs:16389`) must print
  `asked > made`; a same-route A/B (`LVINUX_JOIN_BARRIERS=1`, or
  `LVINUX_AB=30,LVINUX_JOIN_BARRIERS`) with no fps/preparing change means no
  win here; any corruption or device loss is a correctness fail. replay5's
  absolute numbers are doc-comment only (no capture in the clone) and do not
  transfer without the re-measure.
- **waits/Asked vs our `pack_barrier_groups` — A/B-only, no port (a-mem)**:
  xmem's `waits.rs:31-155` parses each title barrier group into a u8 stage word
  (COMPUTE/DRAWS/SHADERS/UNNAMED), drops no-sync/read-read, buckets `sync_before`
  into COMPUTE or DRAWS, and emits one stage-scoped global `after(stages)`
  (`SyncBefore` COMPUTE_SHADING or VERTEX|PIXEL, `SyncAfter` ALL_SHADING,
  UAV->UAV), or one legacy UAV when imprecise; it discards the title's
  `sync_after`. Ours (`list.rs:3668`, replay :3842-4013) keeps `sync_before` and
  `sync_after`, maps resources, aliasing and buffer/texture cases, dedups, and
  gates on `enhanced_barriers` (`list.rs:3855` — the earlier "no capability
  gate" claim was wrong). Ours subsumes Asked's skip/unknown/capability
  decisions; where they differ it is a trade, not a missing feature (Asked's
  after is broader, its access narrower). One A/B is warranted on the structural
  question only: N per-resource barriers (ours) vs 1 global per title call.
  Three arms: A0 baseline (one legacy global UAV per group call), A1
  `LVINUX_NARROW_BARRIERS=groups`, A2 a new `asked` token at
  `host/place.rs:71-108` plus ~70 replay lines (reuse the `group_barriers`
  parser :3380-3417, apply waits.rs:85-119, one `after(stages)` global or a
  legacy UAV; keep our `State::synced()` bookkeeping); interleave A0/A1/A2
  twice, one route, muted. Logs that must move: ours `place.rs:147-166`
  (skipped/narrowed/global), `copystat.rs:1981-2000` call classes, the Asked
  shim's class/shape histogram; `barstat::enhanced` is called only at
  `place.rs:405`, so add the replay calls (:3969-4011) before using barstat as
  the counter; watch wall ms and cpu (`host.rs:16828-16830`). Decision: A2 wins
  beyond spread -> add the stage mapping as `groups,asked`, not the module; A1
  wins -> drop Asked; within spread -> keep ours. Take its diagnostics histogram
  regardless. Note xmem HEAD has no `LVINUX_PRECISE_WAITS` (removed after
  `3d99785`), so the shim needs our token either way.
- **Leila #1 placed title-owned copies** (`LVINUX_PLACED_TITLE=1`, patch 0010;
  `place.rs:245,261`, `host.rs:13147-13168`, `:6060-6064`). Measured (RTX 2060 SUPER):
  median 88.5 -> 73.9 ms at a save, wait for flights 6-21 -> 2-4 ms; with
  `LVINUX_FILL_TITLE=1` waits behind placed copies 266 -> 5. No-code A/B first:
  `LVINUX_FILL_TITLE=1`, `LVINUX_FORWARD_PLACED=1` (both off).
- **Leila #2 thin gate + dynamic slot wait** (`list/thin.rs:96`,
  `descriptor/host.rs:3634-3653`, `draw.rs:3317-3321,3393-3397`, `host.rs:6721`).
  Measured: frames with a settle 92.7 ms / 25.7 ms card idle vs 68.1 / 3.1 without;
  15-340 draws/frame dropped in 15 of 106 s. Gate: check "dynamic slots: N asked, N
  refused" (`copystat.rs:1804-1812`) and "waited for flights" (`host.rs:6162`) — run M
  had 0 settles and no refusals, so likely dormant here.
- **Leila #3 no-wait for per-material `CS_RaytracingResolve`** (`pipeline/make.rs:98-99`,
  `:622-655`, `:1046`; patch 0002:2415-2448): 279 -> 54 ms/frame while ~1,000 resolves
  compiled — cold-compile windows only; A/B `LVINUX_PIPELINE_WAIT_FREE=1` and
  `LVINUX_RT_BIG_ASIDE` first.
- **ReVIctory PR #3 split large title-memory pool into 64 MB sections — verified
  port plan (a-revictory)**: PR head `054bf1e9`, still open, one file; PR anchors
  `ONE_SECTION :719`, `section_pages_most :731`, `section_lengths :743`,
  `make_sections :759`, split log `:819`, per-section accounting `:831`, tests
  `:4227/:4246`. Ours: module doc `:876-879`, `Section` `:928-1007`,
  `Section::new` `:945`, `XMemAllocatePhysicalPages` `:1389`, accounting
  `:1435-1440`, slices `:1450-1456`, `arrange` `:1930-1931`,
  `LVINUX_REMAP_TIMING` `:2428`. Switch: `LVINUX_SECTION_MB` (pages =
  MiB/PAGE; default 64, `0` = one section per allocation); `whole = on_wine() ||
  n <= ONE_SECTION`, `ONE_SECTION = 256 MiB/PAGE`, so the 185 MB 32-bit heap is
  always one section (`arrange` requires a single `Arc<Section>`); page numbers
  stay consecutive, slices fill across sections. Port: helper trio before
  `:1388` (`ONE_SECTION`, `section_pages_most`, `section_lengths`, and
  `make_sections` that closes partials on failure); creation `:1406-1416`
  (warn + `count = 0` on failure; split log when >1); per-section accounting
  `:1435-1440` (`title_memory_section` + `procmem::section_made` per section;
  `_gone` already in `Section::drop` `:1111`); slice fill `:1450-1456` with `k`
  across sections; trace `:1460-1462` per section; doc `:876-879`. Arithmetic
  checked with python3: 185 MB -> 1 section; 257 MB -> [1024 x4, 16];
  `ONE_SECTION+64 MB+3` -> [1024 x5, 3]; 100000 pages -> 98 sections. Tests
  after `:5849`: `section_lengths` cases, a 185 MB allocation is one section,
  and an `ONE_SECTION+most+3` pool keeps page continuity and `runs == [2,2]`
  across sections; sabotage: `whole = true`, `ONE_SECTION = 64 MiB`,
  `LVINUX_SECTION_MB=0`, and removing the `Arc::ptr_eq` split in `runs`. Wine:
  safe — `NtMapViewOfSectionEx` (`dlls/ntdll/unix/virtual.c:6317`, size checks
  :3418/:3430) has no 64 MB cap and our `Section::window` (`:1040`) already maps
  whole allocations, but the PR keeps `on_wine()` because the Windows stall
  (`MiRebuildLargePages` walking a section's view list) has no Wine equivalent
  and file-backed sections are sparse; splitting there is inert or only adds
  handles. Cache-neutral: placement in HLE, not a translator switch (no KEYED,
  no play default; 64 is the code default). Falsifier on native Windows with
  `LVINUX_REMAP_TIMING=1`: 64 vs `0` from the same save/camera — expect ~98
  sections for the 6.1 GB pool and the 168/90/367 ms gaps (89-93% in
  `MapViewOfFile3`/`UnmapViewOfFile2`) to fall; section count >1 with unchanged
  gaps kills it. Under Wine the switch is inert by design. Risks: a >64 MB
  contiguous placement can stop being one `native_stretch` (`inplace.rs:1021-1039`)
  and copy instead (185 MB protected, other large buffers not); 6.1 GB becomes
  ~98 handles/windows; `procmem` "sections made" goes from 1 to ~98 per large
  allocation.
- **ReVIctory open PRs — zero-code inputs (a-revictory)**: #10 **already ours** —
  `78324212` (2026-11-28) and `2c3d9693` implement the same write-watch in
  `lvinux-hle/src/modules/xmem.rs` (`watched_reservation` `:661-685`, applied
  `:816-826` at >= 1 MiB; `LVINUX_WATCH_LARGE_XMEM`, default on), so the PR's
  `LVINUX_ALLOC_WATCHED_KB` is unread/inert here; its measured 13.2 -> 14.4-15.5
  fps at ~4,600 draws was on a CPU-bound base. The live A/B is
  `LVINUX_WATCH_LARGE_XMEM=0` vs unset, and under Wine the sign may reverse
  (userfaultfd write-watch cost, `dlls/ntdll/unix/virtual.c` UFFDIO_WRITEPROTECT).
  Verified against this checkout (a-revictory, 2026-12-02; static, no run):
  #5 **partial** — host PC FSR upscaling is already ours as `LVINUX_PC_FSR`
  (`apps/lvinux/src/run.rs:393-398`; `fidelityfx::init_pc`
  `crates/lvinux-hle/src/modules/fidelityfx.rs:47-52`; `pc::init/active/create/
  dispatch` `.../fidelityfx/pc.rs:74/132/136/292`; interposition independent of
  4K `fidelityfx.rs:156-165/251-253/353`, `GetProcAddress` wrap
  `kernel.rs:275-288`, Series S native 720p path `run.rs:407-418`), so only the
  exact switch name `LVINUX_FSR_PC` is unread (alias/document, one line). The
  real gap is FSR3 frame generation fed by host PC FSR: `LVINUX_FSR_FRAMEGEN=1`
  is hard-gated on DLSS (`crates/lvinux-gpu/src/streamline.rs:414-415/:459-465`)
  and host FG is FSR4-ML only (`=4`, `streamline.rs:1181-1182`,
  `streamline/fsr.rs:528-541`), so an RDNA3 card would upscale without frames.
  Do not take the branch verbatim. #7 **not wholesale** — the 4K workaround is
  real here via `LVINUX_PORT_CONSTANTS=0` because our default is ON for every
  non-Ampere adapter (`crates/lvinux-gpu/src/port.rs:99-103`, test `:476-481`;
  the docs saying off by default are stale: `port.rs:2`,
  `docs/README-foxhound.md:143`), but the launcher flags do not exist
  (`scripts/play.ps1:15-21`) and the egui HUD has no counterpart
  (`overlay/ui.rs` absent); our panel is
  `crates/lvinux-gpu/src/host/panel.rs:1-11/:341-382` (`LVINUX_PANEL`, F3
  `:50/:59-80`), telemetry `lvinux_gpu::frame_times`
  (`host.rs:16115-16134/:16325`), `framelog` (`:16209`), `LVINUX_CARD_TIME`.
  #8 **already ours and superseded** — dynamic Agility probe and both exports
  (`apps/lvinux/build.rs:19-33`; `apps/lvinux/src/main.rs:50/:52-112/
  :196-223/:233-238/:633`; fetcher/UX `scripts/get-d3d12.ps1`,
  `apps/lvinux/src/play.rs:47-48/:950-1000/:1070`,
  `docs/troubleshooting.md:54-61`); do NOT port its fixed 621, which would
  reintroduce the 0x887E0003 class our dynamic probe fixes. Optional only: a
  1.621 fetcher pin refresh. Remaining PRs ranked (a-revictory, static): **#3
  (head `054bf1e9`, base `30f351de`) port now** — the only unported general
  frame-pacing fix: split large title allocations into 64 MB sections
  (`LVINUX_SECTION_MB`, default 64, 0 = one section; <=256 MB and the 185 MB
  32-bit heap stay one; Wine stays one) so `MiRebuildLargePages` does not walk
  one section's huge view list; measured submit-thread gaps 168/90/367 ms
  (89-93% in the system thread). Ours has no `LVINUX_SECTION_MB`/
  `ONE_SECTION`/`section_lengths`/`make_sections` anywhere (rg;
  `git log --all -S` empty); one `Section` per allocation
  (`xmem.rs:945/1389/1450`); the verified plan is the R5 bullet above. Needs a
  rebase from the old base (its own workspace run: 1443 passed / 7 failed / 63
  ignored) and `LVINUX_REMAP_TIMING=1` 64 vs 0. #11 (`29bbbbd3`): the HUD-less
  half is already ours (FSR3 base plane `streamline/fsr.rs:756-758`; DLSS-G
  `BUFFER_HUDLESS_COLOR` + overlay `BUFFER_UI_COLOR_AND_ALPHA`
  `streamline.rs:2664-2666`); only Series S AMD non-quality preset render-size
  patching is absent (`upscaler_mode` pins 1280x720, `run.rs:326-332`). #10
  already ours (`watched_reservation` `xmem.rs:661-685`, applied `:816-826` at
  >= 1 MiB, `LVINUX_WATCH_LARGE_XMEM` on; its `ALLOC_WATCHED_KB` is unread).
  #4 (640x480) **reject**: wrong default for the 1440p DLSS/full-effects goal,
  empty body, no resolution patcher here. #6 README only. Measured on other
  rigs — port plans first, one A/B at a time.
  **#9 `LVINUX_LANE_PRIORITY`: stop condition met (a-revictory) — no port; our
  tree already assigns these priorities independently of fast-core discovery.**
  PR head `7195c29f` only makes ReVIctory's existing switch work when every core
  is one class: its `ask()` returned on an empty `fast_sets`, so no thread was
  registered and `settle()` never ran. Here every priority call sits outside
  `select_fast_cores`: submit `queue/behind.rs:871-884` then `keep_submit_core`
  (`cores.rs:412-440`, call `:429`, `LVINUX_SUBMIT_PRIORITY` clamped -2..2);
  named helpers `ask()` sets `LVINUX_HELPER_PRIORITY` before the selection
  (`cores.rs:501-509`); lists `keep_list_worker` (`:477-487`); helper pools
  `Priority::new()` (`:570-592`, `LVINUX_HELPERS_RAISED` above normal); callers
  `land.rs:244-250`, `shadow.rs:2765-2767`, `list/thin.rs:502-505`.
  `cores.rs:511-533`'s empty-set return skips only `SetThreadSelectedCpuSets`,
  never a priority call; rg finds no `LVINUX_LANE_PRIORITY`/`Part`/`settle`
  here. Zero-code equivalent of the PR's on state: `LVINUX_SUBMIT_PRIORITY=2`
  (plus `LVINUX_HELPER_PRIORITY=1` under bare `lvinux run`; `play` already
  supplies 1, `play.rs:79`). Wine: `SetThreadPriority` is implemented
  (`kernelbase/thread.c:607` -> `NtSetInformationThread`, server `thread.c:811`
  -> `apply_thread_priority`) and effective when RLIMIT_NICE allows (this host:
  hard 31 -> nice -1/-3); with the common RLIMIT_NICE 0 it is inert.
  `SetThreadSelectedCpuSets` is a TRUE-returning stub
  (`kernelbase/memory.c:1559`), so CPU-set placement and the PR's NULL/0 call
  are no-ops under Proton and the "kept on the fast cores" info line can be a
  false positive. Expect neutral on the 445 ms d9978 dispatch; small only in
  CPU-bound/lighter frames. If priority is ever A/B'd, log it after
  `cores.rs:429` and use two runs (`LVINUX_SUBMIT_PRIORITY` is read once at
  thread start; `LVINUX_AB` cannot flip it).
- Per-pipeline completion wake (foxhound #4): ours broadcasts global `DONE`
  (`pipeline/make.rs:437,549,1063-1081`); compile storms only.
- `available_parallelism` cached (foxhound #5): ours recomputes per refresh batch
  (`shadow.rs:2702-2710`), ~0.6% of the submitting thread.
- JOIN_PARTS: mandy 8 vs ours 1 (`host.rs:6350-6371`; -8.9+-0.4 ms frame,
  -12.6+-0.4 ms submit); vesper's launcher runs 16 (`README:176`). No-code A/B:
  `LVINUX_JOIN_PARTS=8` and `16` (menu offers 8, `host/menu.rs:300`); fps moves
  only if the card is not the wall.
- SEND_OWN pre-warmed slab (vesper/mandy `host/send.rs:2-29,:284-296,:400`): one
  upload slab per submission, pre-warmed; an 862.9 ms stall became 2.1 ms and phase
  p95 216.4 -> 176.4 ms. Ours: sender thread + pooled staging (`host.rs:5731-5805`,
  `pool.rs:33-59`). Stall-class — check send-path allocation during RT write-back
  peaks only if a >100 ms stall shows a send-thread gap.
- KEEP_BY_LIST / CLOSED_AHEAD / SECTION_MB (mandy #9): absent here.
- ReVIctory GPU-local fault sink (`memory.rs:367` in the clone): swap `SLOT_FAULTS` to
  a GPU UAV buffer once faults >= `FAULTS_ALL`; ours scans shared memory
  (`memory.rs:114,942`). Small.
- xmem PRs #3/#1 (list resets / borrow recording): stability only — act only if long
  runs leak or remove the device.

### R6. Group pack (mandy #8) — gated on the heavy-frame backlog
Their `shader/emit/lower.rs:2049-2062`: pack groups <=32 threads, barrier-free.
Unmeasured in game. The old rationale ("card time 0.08 ms vs 449 ms wall") is refuted
(a-shader-rt): that 0.08 row is the account-picker vertex+pixel pipeline in a
different run whose median frame is 4.2 ms; d9978's own cardmeter row is **445.17 ms
per binding** (459.5 ms each, 1.0 bindings) in the heavy run. Group pack matters
only if `DISPATCH_END` instrumentation (backlog #1) shows the dispatch itself, not a
post-bind wait, owns the 445 ms and the launch is occupancy-bound.

### R7. Tightest-hole pool — contradictory evidence, do only on observed pressure
Foxhound (`47bd47b`): first-fit -> tightest-fit, 1.1-1.9 GB stranded on a 12 GB 4070
SUPER. **But** SandBar `3313246` (same idea, from xmem `ce61ce3a`): "on the RTX 3080
it changed nothing measurable (24.5 vs 23.9 fps, 0.5 GB free in blocks either way)".
Ours first-fit (`pool.rs:243-256`). xmem PR #44 same family, no controlled A/B — skip
unless `LVINUX_POOL_STATS` shows fragmentation; PR #109's bug is already fixed in our
`shadow.rs:621-715`.

### R8. BLAS refit sanitisation cache (a-shader-rt; minor, measured ceiling)
`hwrt.rs:3638` `clamp_ib` and `:3662` `copy_vb` run at every build and refit;
`validated_ibs` (`:3565-3570`) caches only the CPU max scan and only for updates;
meshlet IB (`:3511`) and quant24 VB are already cached. Run 173821: 305,350 refits
vs 16,137 builds, BLAS prep 75,283 ms cumulative; sampled 40 ms prep per 5 s wall
(~1.2 ms/frame at 150 ms, 5-10 ms in the 0.6-1.2 s heavy scene; 1.5% + 0.07% wall
over the 5,010 s log, ~9 ms of a 594 ms frame — a-shader-rt). vkd3d-proton 3.2.0's
RTAS batching (`command.c:21562-21582`) cannot reduce this: the cost is recorded
before the D3D12 build call, and our wave batching (`hwrt.rs:2784-2797`) already lets
vkd3d emit one `vkCmdBuildAccelerationStructuresKHR` per wave;
`VKD3D_CONFIG=extra_rtas_sync` only adds flushes (a-revictory). Risk: stale cache
if the title rewrites the source buffer in place — key on the shadow buffer's
revision. Test: count `sanitize()` calls/frame, then A/B skip-if-source-unchanged.

### R9. CUDA recompilation (a-leila research) — no-go as a project
Full hot-dispatch-to-CUDA is not a performance project on this stack. Both paths end
in NVIDIA SASS on the same SMs; the driver/compiler delta is single-digit to ~20%,
not 2x. The production-proven route is `VK_NVX_binary_import` through vkd3d-proton
(its D3D12 extension already implements it: `device_vkd3d_ext.c:174-260` cubin
creation, `command_list_vkd3d_ext.c:73-118` launch, `:286-390` CUDA surface/texture
handles, gated at `device.c:2339`; commit `55a2e43`). Limits: images only — buffers
and the title's raw 40-bit VAs are not exposed, and formatted surface writes need
inline PTX; d9978 is 8,245 ops and touches textures, so any buffer/VA read needs a
VA-translation layer that does not exist. A separate CUDA context is worse:
vkd3d-proton exports no fd/dma-buf and `D3D12_HEAP_FLAG_SHARED` is native-Win32-only
(`resource.c:4465-4490`). RT cores are unreachable without OptiX, and d9978 has no
ray-query intrinsics. Effort: 1-3 day stub-cubin spike, 2-4 weeks hand-port for a
ceiling, 2-6 months for an automated GFX10->CUDA backend. **Go only if** GPU
timestamps prove d9978 >=300 ms GPU-busy, launch/occupancy is known (backlog #1),
R1a/R1b/R1c are measured and it is still >300 ms, the pass binds images only, and a
stub cubin imports here. Prior art: ZLUDA (vosen), Slang CUDA/PTX target, NVX
refpages, `VK_NVX_binary_import-example`, CUDA graphics interop doc, OptiX 9 guide.

### R10. Streaming/faults (NVIctory survey)
- **Fault drain + prefetch (verified plan, a-mem)**. Ours drains once a frame at 128
  pages, no prefetch (`memory.rs:112`, `take_faults` :942-1001, call :1261-1264);
  NVIctory (clone `5a4f6d3`) drains per command list at 2,048 pages/frame
  (`memory.rs:52`, per-list hook :683-685) and pre-maps the block around each fault.
  **Premise correction: its code maps `page & !1 .. +2`, a 128 KiB / 2-page block,
  not the 256 KiB its comment (:485) and this roadmap claimed; a 4-page block would
  be `page & !3 .. +4` (262,144 B). Replicate the code (2), not the comment.**
  Arithmetic: PAGE 64 KiB; 128 pages = 8 MiB, 2,048 = 128 MiB; the 1,024 MiB cap
  (`fault_limit` :118-132) fills in 8 fast frames. Port `LVINUX_RT_FAULT_FAST`
  (=1 only, off): `FAULTS_FAST=2048`, `FAULT_SPAN=2`, `fast_switch`/`fault_fast`
  (OnceLock), `fault_block`, `fault_budget`; `Memory.faults_made` :211;
  `ready()` :1260-1269 resets it on frame change and, after the diagnostics block,
  `if fault_fast() && list.first_use(FAULT_DRAIN) { m.take_faults(); }` with
  `FAULT_DRAIN = usize::MAX - 0x6e` (free: READ 0x6d at :1285, picked 0x7a, draw
  0x77-0x79; `HostList::first_use` host.rs:12937-12939, cleared on reset
  :11475-11570); rewrite `take_faults` to early-return at the fast budget,
  sort+dedup, map `fault_block..+FAULT_SPAN` only while under budget/held limit and
  not copied, `faults_made += 1`, and keep the existing `bring` for every held page
  (off path identical, including pages past the budget). No submit-path change: the
  drain is at record time under the memory mutex; pages reach the card through the
  existing bring_up/refresh (`memory.rs:1043-1051`, :1340/:1407).
  Tests/sabotage: extend `fault_budget_and_switch_have_sane_defaults` (:1782-1790)
  with the strict parsing/budget/128 MiB asserts (sabotage `is_some_and` ->
  `is_none_or`, 2048 -> 128); new `a_fault_makes_its_aligned_block_ready` (span 1 /
  unaligned mask / span 4 each red); `fault_notes_are_deduped`; marker-collision
  assert (0x6e -> 0x6d red). The per-list placement has no bare-runner test
  (`HostList` needs a device) — rig falsifier only, do not fake it. Falsifier (two
  60 s captures, muted, off vs on): grep `title memory by address:`
  (`memory.rs:1072-1078`), the `no copy` warn (:992-998) and `ms in ready`; on the
  cut, held pages jump by up to 2,048 and stand-in latency falls from ~16-20 frames
  to ~1, black RTGI walls gone; unchanged counters or pictures -> drop. No scene
  gate needed (no faults early-returns :956-958); keep default off until both
  captures pass, then add to `play.rs` SETTINGS. Never combine FAST with
  `LVINUX_RT_FAULT_KEEP=0` (`FAULTS_ALL=2048` is consumed in one fast frame).
- **DirectStorage BCPack cap — histogram first, cap only if it binds (verified
  hunks, a-mem).** The 1,998 ms was a `0.0 MB` plain geometry read with
  synchronous archive opens (`flags = 0`), not BCPack (`RENDER_JOURNAL.md:195`);
  p50 911.8 -> 412.8 ms / card_wait -46% / "0 >250 ms" are iteration #14's
  four-cause bundle (`:193-209`), no cap-only measurement exists. Ours already
  has the 128 MiB staging floor (`crates/lvinux-hle/src/modules/dstorage.rs:
  356-365`) and an overlapped reader (`:635-702`; default IO `Handles`, one
  handle per worker, `:470/:478-489`), so only the cap and its histogram are
  missing; the heap-pacing causes do not exist here (`heap_worker.rs`/
  `MAX_LISTS_PER_SUBMIT`/`take_ready` absent), so a cap A/B here is
  single-variable and its only defensible metric is the slow-request histogram
  (not p50/card_wait).
  **H1 histogram — IMPLEMENTED (a-mem, 2026-12-02), +77 lines in
  `dstorage.rs`, diagnostics only:** `Slow { slowest: (u64, u32, u64), counts:
  [u64; 4] }` and pure `slow_arms(ms, bcpack)` at `:958-990` (index = plain
  >=250 ms, plain >=1 s, BCPack >=250 ms, BCPack >=1 s); folded into the open
  stats after the `bcpack` stat; a separate 5 s `tracing::info!` line after the
  existing debug summary with `std::mem::take` reset; tests at `:4206-4217`
  (249/250/999/1000 boundaries, fold + slowest). xwin check on the
  pre-refinement revision: `Finished dev profile`, EXIT=0 (log
  /tmp/dstorage-xwin-check.log); the final revision's rerun and the Wine tests
  were blocked by another lane's transient `E0583` (now resolved) — a-mem is
  rerunning. Sabotage (`ms >= 250` -> `ms > 250`) queued. The late refinement
  also split the 5 s line out separately.
  **H2 cap — IMPLEMENTED behind a default-off switch (a-mem, 2026-12-02):**
  `half_pool(workers) = (workers/2).max(2)` and `bcpack_cap(workers)` read
  `LVINUX_DSTORAGE_BCPACK_CAP` once via `OnceLock` (:385-401; unset/empty/`0`/
  malformed -> `usize::MAX`, `half` -> `half_pool`, `<n>` -> n); the limit is
  set in `scheduler()` before any worker spawns (:1142) and announced at info.
  `Lanes` gains `bcpack_in_flight`/`bcpack_limit` (:1044-1045); `open(id)`
  after `fits` (:1673-1674); `start` filters class and lane selection through
  `open` and sets `starved` when every remaining head is cap-blocked;
  `fitting` adds `&& self.open(id)`; increment :1642, saturating decrement
  :1710. With the switch unset the `open` short-circuits true and the
  selection reduces to the old one, so scheduling is identical. Tests
  (:4291+): `a_full_bcpack_cap_holds_a_bcpack_head_but_not_a_plain_one`,
  `the_bcpack_cap_is_off_unless_asked_for`, `half_the_pool_is_the_console_bcpack_cap`.
  Evidence: `cargo xwin check --locked -p lvinux-hle --all-targets` EXIT=0
  (13.35 s, /tmp/dstorage-xwin-final2.log); Wine tests `3 passed; 0 failed`
  (slow filter) and `5 passed; 0 failed` (bcpack filter); sabotage `open`'s
  `<` -> `<=` turned the cap test red (dstorage.rs:4302), reverted green.
  Diff: dstorage.rs +190/-5. **Falsifier (run-wave):** two muted 60 s
  captures, cap unset vs `half`, `LVINUX_LOG=debug`; bind only if
  `bcpack_workers` reaches workers/2 while plain >250 ms is non-zero; keep
  only if worst/plain counts fall, `bcpack_mb` stays within noise,
  world_frames/p50 do not regress; unchanged -> drop the cap, keep H1. Free
  experiment first: `LVINUX_DSTORAGE_IO=overlapped` vs `Handles` (targets the
  actual 1,998 ms cause).
  **Run-wave capture protocol (a-mem, 2026-12-02):** two muted 60 s captures
  of the same save, scene and camera path, with the cap switch as the only
  difference. Build the `diag` profile with `--features diagnostics`
  (`Cargo.toml:80-83`): `LVINUX_LOG=debug` shows only INFO lines in a plain
  release exe (`crates/lvinux-core/src/logging.rs:4-7/:31-35`), so a release
  pair can read the slow-request line but not `bcpack_mb`/`bcpack_workers`,
  and the bind rule needs them. `LVINUX_LOG` is kept by `play`
  (`apps/lvinux/src/play.rs:182`); every other `LVINUX_*` switch is stripped unless
  passed as `--set` (`play.rs:173-200`). Arm A: that exe, `LVINUX_LOG=debug`,
  no cap switch. Arm B: the same exe,
  `--set LVINUX_DSTORAGE_BCPACK_CAP=half`. Keep
  `LVINUX_DSTORAGE_WORKERS`, `_PRIORITY`, `_STAGING_NEXT` and `_IO` at the
  same (default) values in both arms. Mute the Wine sink inputs before the
  first sound and re-check after the menu and any movie
  (`pactl list sink-inputs` -> `pactl set-sink-input-mute <id> 1`).
  Per 5 s window, read: the arm line `dstorage: BCPack concurrency cap`
  (`workers`, `cap`) or `cap off` (`dstorage.rs:400-403`); the debug summary
  `dstorage: last {:.1} s` for `bcpack_mb` and `bcpack_workers`
  (`dstorage.rs:1575-1576`); the info line `dstorage, slowest request in the
  last ...` for the slowest (ms, MB, options) and the four counts (plain and
  BCPack, over 250 ms and over 1 s; `dstorage.rs:1583-1592`). Discard every
  window that overlaps the load, the shader preload, a teleport or the
  scene's first seconds; only windows wholly inside the steady 60 s count.
  Attribute the arms by the
  `runner ... config_info` line (`crates/lvinux-loader/src/lib.rs:107-112`)
  and line 1's switch list (`play.rs:1364`): same runner and lib path, same
  scene and settings, same switches except the cap.
  Bind: `bcpack_workers` reaches the printed `cap` in a window whose plain
  >250 ms count is non-zero. Keep: worst/plain counts fall,
  `bcpack_mb` within noise, world_frames/p50 do not regress. Drop: unchanged or
  worse, `bcpack_mb` down, or p50/world_frames regress — keep H1 either way.
  A pair is invalid if the runner or arm line differs, if any switch other
  than the cap differs (IO, workers, priority, staging included), or if a
  window is not wholly steady.
  The free experiment comes first, with the same discipline:
  `--set LVINUX_DSTORAGE_IO=overlapped` against the default `handles`
  (`dstorage.rs:462-496`: `handles` is one handle per worker, `overlapped` one
  handle whose reads the host runs side by side), because it targets the
  1,998 ms cause the journal names (synchronous archive opens), not the cap.
  Do not combine the two pairs.
- Staging pool 512 MiB / 16 MiB entries (`texture.rs:89`) halved page faults on WDDM
  but the iteration is confounded and WDDM-specific — low confidence under Proton.
- **Reject `LVINUX_FRAME_CLOCK`**: dilates title time below 30 fps and inflated
  NVIctory's cutscene fps +69-98% by slowing the game, not rendering — it corrupts
  timing. Their queue ordering is moot: `make.rs:265-276` already skips
  `CS_RaytracingResolve` under hardware RT.

### R11. Wine stack lever — wineserver memory-view tree (measured in our notes)
Stock Wine's server finds a memory view by walking a list of all of the process's
views on every map and unmap (Wine bug 60868, fixed upstream `3217449b1f`, not in
Proton Experimental 11.0-20261112); the title keeps tens of thousands. A server
built from Proton's own Wine commit with BrayanOfficiel/LVInux-linux's
`wineserver-view-tree.patch` (2 runs each, same save, chase cutscene): **19.1 and
19.3 fps against 13.7 and 15.3**, preparing 30 ms a frame against 54-88, no frame
under 8 fps against 5 and 12 lines (`docs/linux-proton.md:305-313`). A Wine build,
not a game or layer patch. Expected +30-40% on the cutscene — the largest measured
stack lever after R0a/R1a.

Verified end to end, no game run (a-sync, 2026-12-02):
- **Runner correction (a-sync)**: the recipe was first verified against
  Experimental `experimental-11.0-20261112` (wine pin `5b557605`, 2026-11-11), but
  that is **not what runs**: the Dec 1 session used the `Proton-CachyOS-vkd3dm`
  overlay (stock Latest's proton script/version + vkd3d-proton 3.2.0 debug DLLs),
  prefix `lvinux-prefix-cachyos`, `config_info` `CachyOS-11.0-100` — wine pin
  `cd14106e` (cachyos-11.0-20261015-slr, buildid 1792530497). Faugus's stored
  default is still `Proton-CachyOS Latest` (`config.json:9`); the per-run dropdown
  was the overlay.
- Fix absence: the fix `3217449b1f` (2026-11-25, "server: Store per-process memory
  views in an rbtree", `mapping.c` +59/-45) is not an ancestor of any Proton pin:
  `5b557605` (merge base `db11d0fe` "Release 11.0"), CachyOS `cd14106e`, nor the
  newest Experimental `experimental-11.0-20261123b` (wine `4c5e47d4`, 11-23). The
  fix lives on Wine master; Valve's 11.0 branch does not carry it, so no Proton tag
  or rebase gets it. It goes obsolete when Valve syncs past it.
- Patch: `scripts/wineserver-view-tree.patch` (BrayanOfficiel/LVInux-linux,
  GPL-3.0, pushed 2026-12-01; Wine part LGPL-2.1+; credits ajsem1337 and
  Marvisak/VIctory issue #340). Touches only
  `server/{file.h,mapping.c,process.c,process.h}`; keeps the per-process list and
  adds a base-address rbtree beside it (upstream keeps the list only for image
  mappings). Against Experimental `5b557605` its pre-image blobs match
  byte-for-byte. Against CachyOS `cd14106e` they do **not** (`mapping.c c3d13e57`
  vs `b9b1b630`, `process.c 20718ec0` vs `287718ad`, `process.h 2244f4d4` vs
  `5d157d6`; only `file.h d5166815` matches), yet `git apply --check` exits 0 and
  the hunks land. If it disappears, rebase `3217449b1f` onto the pin.
- Option (a) — **built at the CachyOS pin (a-sync, 2026-12-02)**: source is
  CachyOS/wine-cachyos at exactly Wine tag `cachyos-11.0-20261015-proton`
  (`cd14106e`, 2026-10-20); the patch applies with no fuzz (offsets: `mapping.c`
  hunk #7 at 1800 +1, `process.c` +3, `process.h` +1; +52/-15 across 4 files).
  Server-only build: 23 s on 16 cores, `build/server/wineserver` 918,856 B,
  sha256 `cb6c16f2…`; `init_process_views`/`add_process_view`/`compare_view_base`/
  `find_mapped_view` all resolve. Option (b) remains: both A/B arms under
  Experimental, where the pre-images match byte-for-byte. Never mix arms across
  runners.
- Rebuild: `scripts/proton-viewtree.sh`; measured 36 s at the Experimental pin
  including the shallow fetch; **wineserver only** (no request/reply change).
  Regenerating the protocol headers (`tools/make_requests`) is mandatory — the
  committed headers are stale — and matches Proton's own build, so client/server
  ABI agree by construction. At `cd14106e` the committed
  `include/wine/server_protocol.h` says 932, but `make_requests` regenerates
  **933** (26/19 lines); Proton-CachyOS's own build regenerates too
  (`make/rules-wine-requests.mk`), so its client is 933. The Experimental pin is
  **931** — CachyOS adds `get_thread_layout`/`set_thread_layout` before
  `set_thread_desktop` (shifting every later request ID) and `create_thread`
  carries `int is_system`; Valve's newer pin has `SERVER_CTX_VECTOR_REGISTERS`/
  arm64 instead — so the 5b557605-pin build must never be paired with
  Proton-CachyOS. The mismatch is loud, not silent (`server.c:1703` version
  check). Copies the Proton folder by hard links and replaces only
  `files/bin/wineserver`.
- Script retarget (verified on `/home/sanjxz/vic-research/lvinux-linux/scripts/
  proton-viewtree.sh`, 124 lines; our tree does not carry it — copy it in when
  landing; apply hunks bottom-up): H1 doc comments (2-19) name the vkd3dm
  provenance (Proton 1792530497 `cachyos-11.0-20261015-slr`, CachyOS/wine-cachyos
  `cachyos-11.0-20261015-proton` = `cd14106e4fc0f96006005b07985e49cc1517e9c0`).
  H2 STOCK discovery (30-42): exact
  `compatibilitytools.d/Proton-CachyOS-vkd3dm` paths first (XDG, ~/.steam, ~/.var
  Flatpak), then `Proton-CachyOS*vkd3dm*` and `Proton-CachyOS*` fallbacks that
  skip the duplicate by a `realpath -m` compare with `$OUT`; error text
  "Proton-CachyOS not found"; warn when the chosen folder is not `*vkd3dm*`
  (same version string, 3.1.0 DLLs otherwise). H3 version parse (44-50):
  `version=$(awk '{print $2}' "$STOCK/version")`; case on
  `cachyos-11.0-20261015-slr` -> `CachyOS/wine-cachyos` + `cd14106e4fc0…`; any
  other build is refused ("pin its Wine commit"), never guessed — this stops the
  nightly being built silently. H4 cache name (52) `wine-cachyos-$commit` (keep
  the 933-protocol tree out of the Valve `wine-<commit>` names). H5 fetch (57)
  `git -C "$src" fetch -q --depth 1 "$wine_repo" "$commit"`. H6 message (124)
  uses `$version` (`$tag` is gone). Build steps and the 24 `--without` flags
  (59-81) are unchanged; duplicate/MARK/runtime-check logic (84-123) unchanged;
  run with `PREFIX=~/Games/lvinux-prefix-cachyos`. Do not touch lines 97-101:
  `rm -f "${OUT:?}/files/bin/wineserver"` before the copy is load-bearing — the
  stock wineserver inode is shared by both Latest and vkd3dm (nlink 2), so a
  plain `cp` would rewrite the shared inode and corrupt both runners.
- Risks: a Steam update replaces stock Proton but not the patched duplicate — rerun
  the script; a stale server keeps serving the old binary until `wineserver -k`;
  the patch assumes views never overlap. GE-Proton cannot shortcut it: tag
  `GE-Proton11-15` (`c646a792`) pins wine `0be231de` (2026-11-28) and the fix is
  not an ancestor of it; its source has no view-tree code (`struct list views`
  still in `server/process.h`) — mandy's "GE-Proton carries it" claim is false,
  for the same 11.0-branch reason.
- **Arm prepared (a-sync, 2026-12-02; nothing run, no wineserver touched, nothing
  written to `compatibilitytools.d`).** The valid patched server is
  `/home/sanjxz/vic-research/wine-cachyos-pin/build/server/wineserver` — 918,856 B,
  sha256 `cb6c16f2…`, symbols `init_process_views` 0x3a650 / `compare_view_base`
  0x37cc0 / `find_mapped_view` 0x3a670 / `add_process_view` 0x39760, protocol 933,
  matching the vkd3dm runner's client. The lookalike at
  `wine-viewtree/build/server/wineserver` (914,384 B, sha `b75ed3f2…`, 0x3a550/
  0x37bc0/0x3a570/0x39660) is the Experimental pin `5b557605`, protocol 931 —
  pairing it with this runner aborts `wine client error: version mismatch 931/933`
  (`dlls/ntdll/unix/server.c:1703-1709`); leave it untouched. Duplicate at
  `~/.local/share/lvinux/proton-viewtree`: `cp -al` 9,511 entries on fs 66308;
  OUT wineserver ino 2580053 nlink 1 918,856 B sha `cb6c16f2…`, `cmp` == source;
  DLLs still STOCK inodes 1868125/1868129 nlink 2 sha `0c683ced…`/`41391257…`;
  STOCK wineserver ino 3158820 nlink 2 967,352 B sha `01102088…`, STOCK mtimes
  unchanged; tree manifests identical apart from the replaced server and the
  `.lvinux-viewtree` marker (9,511/9,512 entries, sha `6b49a065…` both). Every
  OUT file except the server is STOCK's inode — never edit in place; `rm` then
  copy.
- A/B runbook (a-sync, this machine; nothing installed): duplicate the runner with
  `cp -al "$STOCK" "$DUP"`, replace only `files/bin/wineserver` with the 918,856 B
  build (sha256 `cb6c16f2…`) and write a `.lvinux-viewtree` marker; `STOCK` =
  `~/.local/share/Steam/compatibilitytools.d/Proton-CachyOS-vkd3dm` (the pinned
  baseline runner), OUT default `~/.local/share/lvinux/proton-viewtree` (outside
  `compatibilitytools.d`, so discovery can never mistake it for STOCK). Hard-link
  identity evidence: same filesystem (`stat -c %d` = 66308); the vkd3dm DLLs are
  inodes 1868125/1868129, nlink 1 -> 2 after `cp -al`, sha256
  `0c683ced…`/`41391257…`; the stock wineserver inode 3158820 is shared by BOTH
  Latest and vkd3dm (nlink 2), hence the `rm` above. If hard links fail, `cp -a`
  and compare sha256 instead. Pre-flight each arm: `pgrep -a wineserver`, kill
  every other prefix's server; `stat -c '%i %h %s'` the arms' DLLs and
  wineservers; symbol discriminator: stock `nm` has `add_process_view` 0x3c9c0
  and `find_mapped_view` 0x3e2c0 only (`init_process_views|compare_view_base`
  count 0), patched count 2 (0x3a650/0x37cc0). Start the arm's client once
  (`WINEDEBUG=-all wine cmd /c exit`), check
  `readlink /proc/<pid>/exe` names the arm's binary, then `wineserver -k`.
  Launch by explicit `PROTONPATH` (not Faugus's dropdown) with the baseline env
  copied from the Proton log: `PROTONPATH="$ARM"
  WINEPREFIX=~/Games/lvinux-prefix-cachyos/pfx GAMEID=0 PROTON_LOG=1
  VKD3D_CONFIG=descriptor_heap VKD3D_DEBUG=warn PROTON_ENABLE_NVAPI=1
  PROTON_ENABLE_WAYLAND=1 WINEFSYNC=1 WINE_USE_EGL=1 ... umu-run
  ~/vic-runs-keep/lvinux-p23.exe play` (Series X default; `play` picks the title
  beside the exe; same prefix both arms, no wineboot/registry edits).
  `PROTON_LOG` writes the same `~/steam-0-cachyos-...-slr.log` for every arm —
  rename it between arms and check line 2 `Proton: 1792530497
  cachyos-11.0-20261015-slr` plus the `PROTONPATH:`/`WINEPREFIX:`/`WINEDLLPATH:`
  lines. `config_info` is rewritten on every arm switch: snapshot
  `config_info.baseline-vkd3dm` first, and require line 3 == `"$ARM/files/lib/"`
  for each arm. While running, verify the server's readlink and the game env
  (`WINEDLLPATH` must name the arm); `pgrep -f 'lvinux-p2[3]'` avoids matching
  its own command line. The script's built-in check (104-123) takes the first
  wineserver, so run it with `PREFIX=~/Games/lvinux-prefix-cachyos` after
  killing other prefixes' servers. Mute every game sink input as it appears
  (`pactl set-sink-input-mute`), close via the game window (never kill), wait for
  the server to exit. Order stock, patched, stock, patched, same save and cutscene
  span; copy each `.../AppData/Local/lvinux/logs/lvinux-nvidia-play-<UTC>.log`
  immediately. Greps: `[0-9.]+ preparing`, `frame times:` (median/p95/p99),
  `preparing per frame`; cutscene-window medians from the UTC timestamps. The
  reference 19.1/19.3 vs 13.7/15.3 fps and 30 vs 54-88 ms were an RX 6950 XT under
  Experimental — direction only. Falsifier: patched preparing median stays in the
  stock band and fps does not rise across both pairs -> R11 dead. Record readlink,
  T0/TC, log first line, `adapter=`, and runner. Runner marker is IMPLEMENTED
  (a-sync): `lvinux_loader::log_runner()` at
  `crates/lvinux-loader/src/lib.rs:107`; `RUNNER_VARS` is 12 names at `:86-99`
  (PROTONPATH, WINEDLLPATH, 9 `STEAM_COMPAT_*`, GAMEID — never the wider
  environment, which can hold secrets); pure `runner_line()` at `:128` (quoted
  values, `<unset>`, `config_info` first 3 lines via `config_info_dir()` at
  `:117`, reading `$WINEPREFIX` then `$STEAM_COMPAT_DATA_PATH`); called in
  `apps/lvinux/src/run.rs:359-361` immediately after `Config::load` at `:358`.
  4 host tests at `lib.rs:160-215`; sabotage dropping GAMEID turns 2 red;
  `cargo xwin check -p lvinux` EXIT=0. Caveat: the host `lvinux-loader`
  suite has one pre-existing failure,
  `prepare::tests::title_patches_check_before_they_write` (reads current_exe
  as ELF — host-inapplicable), not from this change.
  `PROTON_LOG=1`/`VKD3D_DEBUG=info` remain the external fallbacks. Partner
  `scripts/proton-run.sh` still defaults to Experimental (:25-30, retarget the
  same way), its `PREFIX` default is `~/.local/share/lvinux/proton`, and it
  exports `WINEDEBUG=-all` plus RADV flags the baseline env lacked — use the
  umu-run line for a baseline-comparable A/B. The earlier `no_descriptor_heap`
  A/B (`docs/linux-proton.md:298-303`) was run on an unidentified runner; under
  stock CachyOS 3.1 the flag does not exist — label the runner before quoting it.

### R12. Wine-specific zero-code switches (a-mem, survivors survey)
A/B runbook (a-sync, verified against p23; 12 runs, ABBA, one decision rule):
- Premise corrections: `LVINUX_INDIRECT_WIDE=force` is a no-op here — `wide_card()`
  already admits NVIDIA (`indirect.rs:314-316`, `matches!(vendor, 0x1002 | 0x10de)`,
  commit `ba0cbb7c`, in p23), so the informative A/B is unset (2^20) vs `=0`
  (65,535). `LVINUX_AB` cannot be used with `lvinux-p23.exe`: it is a plain
  release build and `mod ab` is gated
  `#[cfg(all(windows, any(feature = "diagnostics", feature = "ab")))]` (`lib.rs:211`);
  all three switches are read once per process -> separate runs. Pass switches with
  `--set NAME=VALUE`, never as outer env: `play::prepare` strips every inherited
  `LVINUX_*` not in `KEPT` (`play.rs:1368-1377`, allowlist :173-195), and `--set`
  merges at :571-577, written to the env at :1376-1378. The log's first line is the
  arm marker: `# console=... build=release switches: ...` (`play.rs:1364`); every
  arm must show its switch there (or omit it).
- Common setup: `/home/sanjxz/vic-runs-keep/lvinux-p23.exe` (16,690,176 B,
  2026-12-01 07:04:30 +0300), Proton-CachyOS-vkd3dm, `umu-run`,
  `WINEPREFIX=/home/sanjxz/Games/lvinux-prefix-cachyos`, `GAMEID=0`,
  `VKD3D_DISABLE_EXTENSIONS=VK_NV_raw_access_chains`; same save/route/settings as
  the 15:25 shot, add only `--set LVINUX_TIMER_LOG=1` plus the arm switch; mute
  every sink input as it appears. Keep `LVINUX_SWEEP_AHEAD`/`LVINUX_LATE_WAIT_LISTS`
  unset (defaults on / 256, `host.rs:4946`, :5278); never `SWEEP_AHEAD=0` (589 ms
  settles, `host.rs:4929-4948`). Outcome window: the 86 s after the intro cinematic
  + 60 s steady play.
- **`LVINUX_WAIT_RESIDENT=0`** (on unless "0", `host.rs:261-283`; `mapped()` early
  return :372-375, `resident()` :627-631). ON lines `host.rs:444` (n==1 and every
  200) and `:645` (every 1000). 15:25 log: MAPPED 10,600 times (310 coalesced),
  8,840.6 ms, longest 107.5 ms; RESIDENT 11,000, 14.6 ms, 0.1 ms. Fork: 30,800
  waits, 11 s, 43 ms max, fps unchanged. Binding: OFF arms must show zero matches of
  both strings and no device loss (the wait exists because of the n08/n11 losses);
  any wait line in OFF = not bound, abort that arm. Expected: OFF removes ~8.8 s of
  cumulative wait; adopt only if both OFF runs show zero waits, no device loss, no
  artifact.
- **`LVINUX_GUARD_HOT=20`** (ours off unless given, `watch.rs:2933-2955`, doc
  :2921-2932; `LVINUX_GUARD_REST` 3000 us stays, :2895). No p23 log line names it;
  binding = header + source. Outcome: `frame.rs:443` `frame pacing:` with
  `bands=[...]` (over 70 ms = bands[6]) under `LVINUX_TIMER_LOG=1`
  (`frame.rs:358-362`; baseline logs have none). Fork 331 -> 286 frames over 70 ms
  (-14%) at equal steady fps; 50 ms cut as much but cost 1.4 fps. Falsifier: no
  bands[6] reduction at equal fps; two runs/arm may not resolve 14% (the fork's
  50 ms arm spanned 272-315) -> third pair if the spread overlaps. Diagnostics
  cross-check only (17.0 vs 23.5 fps under Wine): `host.rs:13527-13540`.
- **`LVINUX_INDIRECT_WIDE`** (=0 vs unset; `force` = unset here): `widest()`
  `indirect.rs:287-292`, `wide_card()` :314-316, shader `#define WIDEST` :329. No
  log line; binding = header + compiled define. At 1440p the first tile list is
  67,440 -> cut to 65,535, last 1,905 lowest tiles stale (comment :271-278); at 4K
  DLAA 259,200 -> 131,070 run. Falsifier: no stale light/streaks in `=0` (then the
  vendor gate is not reaching DXGI). `=0` is the conservative arm; wide is already
  the p23 default in every Dec shot with no device-loss line; keep wide on NVIDIA.
- Schedule (12 runs, ABBA, blocks adjacent so drift cancels): 1-4 W-on/off/off/on;
  5-8 G-off/20/20/off; 9-12 I-unset/=0/=0/unset. No two switches share a run.
  Decision rule: adopt an arm only if (a) both runs of the arm pass its binding check
  and both controls fail it, (b) its primary metric beats the control in both pairs,
  (c) no device loss/crash/artifact. Otherwise keep today's default. Analysis:
  `python3 -I /home/sanjxz/vic-research/lvinux-linux-agent/linux/tools/prologue-stutter.py <logs>`
  prints frames over 70 ms + steady fps (its copies/textures means read 0.0 on p23).
- **Release vs diag under Wine**: the diag build calls `GetThreadTimes` per
  submission (`copystat.rs:1529-1533`), a wineserver round trip; Slaktarn measured
  17.0 vs 23.5 fps under Wine. The 150/206/594 ms baseline is release (all shot
  logs are `lvinux-p23.exe`), so this applies only to any future diag bench.
- **Batch-buffer residency** (Slaktarn `LVINUX_BATCH_BUFFERS=1`, its
  `host/stock.rs:2,55-62`): 26,000 waits -> 10,300 in two minutes; moot if the
  residency-wait A/B lands. Our tree lacks the switch.
- **Whiplash defaults to compare**: `LVINUX_TEXTURE_STAGE_MS` 16 vs our 24
  (`play.rs:94` vs ours `:90`); `LVINUX_LEVELS_ON_DEMAND` 1 vs our 0 (`:97` vs
  `:92`); one-env A/Bs, small.

### R13. vkd3d-proton stack upgrade (a-revictory audit, 2026-12-02)
Baseline runner pinned (a-sync): `Proton-CachyOS-vkd3dm`, i.e. the CachyOS base
with vkd3d-proton **3.2.0 debug** DLLs — not stock CachyOS Latest (3.1.0,
`0bb64c5`) and not Experimental. Installed Experimental's vkd3d is `2576c0b4`
(3.2.0; dxil-spirv `114e664e`, 2026-11-11). The docs' `20261123b` label is
stale. Upgrades apply to whichever PROTONPATH actually launches; what the 3.2
build lacks, ranked (item 1 is moot for the pinned runner — its 11-30 debug DLL
already carries dxil-spirv PR #371; it only applies to stock 3.1.0):
1. **dxil-spirv PR #371 is missing** (`53aac418` 11-23 plus the non-recursive CFG
   commits `3d98ce0b`/`e6cff0bb`/`e74ef38c`/`3007d9a8`): `114e664e` predates it —
   this is the 7-shader stack overflow in `docs/linux-proton.md:258-317`. Present in
   the `Proton-CachyOS-vkd3dm` debug DLL (replaced 11-30), in master `71cae091b` /
   nightly 20261129 (dxil `b540c8a`, all ~1930 pipelines validated) and `55a2e43`
   (12-01, dxil `93ab44c`).
2. vkd3d `71cae09` 11-25 removes the legacy structurizer; `e4769fdd` changes
   dynamically indexed CBV declarations; `125b127` stops accepting
   RESOURCE_STATE_COMMON as a trivial transition. These are the only upstream
   changes that alter generated SPIR-V for a compute shader — the only upstream path
   that could touch d9978; unproven, needs one A/B.
3. Memory placement: `bf49be0` + `74605aa` (buffer usage by heap type, full usage
   flags for memory types) are the only post-build commits near the 310.9 MB relay
   fetch, but our layer creates and copies those buffers — expected ~0; test with
   `55a2e43` and compare fetch MB/waits.
4. `4ec2b0d` + `7a7565c` (PSO invalidation, viewport/scissor emission) cut rebuild
   hitches only; `5b1089c` and the RayQuery/RTAS-mapping commits (`166ff4e`,
   `ffcf8ed`, `5632b0a`, `30b0eb9`) touch paths this title does not use.
A/B recipe: drop the nightly `d3d12.dll`/`d3d12core.dll` beside `lvinux.exe` with
Proton's `d3d12=n`; same save/shot; grep the seven pipeline names and the cardmeter
d9978/dd24 lines. Descriptor heap needs no upgrade (the default-on flip `de580e75`
is already in `2576c0b4`); keep `VKD3D_CONFIG=no_descriptor_heap` for Xid 31.

### R14. SandBar 0.2.0 upstream-sync items missing from our tree (a-xmem audit)
69 commits, `3b4468d^1..3b4468d^2`. Ranked:
1. **`d3f93a2` legacy_mul smart forms — the R1a-adjacent lever, missing on the path
   we run**: `legacy_mul` takes the smart form (plain product where `a==b`; product
   `+0` for finite constant `|k|>1`; cmp+or+select only otherwise) only under
   `host_rdna() & LEGACY` (`emit/lower.rs:4547-4577`); on NVIDIA `host_rdna()==0`
   (`:1029-1035`), so all 529 d9978 `legacy_mul` ops take the generic 4-op form.
   Port plan (a-xmem, verified at our lines): a once-per-process `OnceLock` switch in
   `cost.rs` that is on only for exactly `"1"`; `LegacyMulForms = 4`, `ALL` 3 -> 7,
   `SWITCHES` 2 -> 3, an `OFF_BY_DEFAULT` entry and `from_values` (cost.rs:21-52);
   `enum LegacyForm { Tested, Plain, PlusZero }` + `legacy_mul_form`; the emit change
   is 6 lines at `lower.rs:4572` (after `let zero = self.s.m.f32(0);`), keeping the
   RDNA branch at `:4549` untouched — only `legacy_mul` changes, not minmax/med3.
   `shader_cache.rs:67` KEYED 47 -> 48 (an unconditional entry churns the cache once).
   Tests: bit-level cases incl. -0 (plain product must keep +0), `0.5 * smallest
   denormal` (guards the multiply-underflow case), `k == 1.0`, square (`a==b`) cannot
   discriminate plain/pluszero, fused-op check; cost-table coverage; a cache-key test
   (unset vs "1"; do not assert unset == "0"). Sabotage: forcing the Tested form
   everywhere must change DXIL; the plain form must be shorter than the generic 4-op
   form; minmax/med3 tests stay green. Upstream ships it `LVINUX_LEGACY_MUL_FORMS=1`
   off until pictures are compared. Run the zero-code
   `LVINUX_HOST_RDNA=1 LVINUX_RDNA_FLOAT=15` probe first — it is the port's upper
   bound; flat d9978 means stall-bound and this drops in priority.
   Measured hit rate (a-leila, today's dumps): d9978 has 550 tested legacy products
   — 56 squares (10.2%) + 33 finite |k|>1 (6.0%) = 89 transformed, net -128 of
   8,218 ops (-1.56%); dd24 649 -> 56 (8.6%, -65/12,641); f22a 106 -> 10 (9.4%,
   -10/12,275). The roadmap's older 529/547/84 counts do not match today's dumps.
   Native cross-check: 546 `v_mul_legacy` + 4 `v_mad_legacy` = 550, same 56/33 site
   for site; d9978's 4 `v_mad_legacy` all multiply an s_buffer value (not a
   constant), so no extra hits. Dynamic: -1.56% static on a stall-bound dispatch
   predicts 0-1% (0-4 ms), not hundreds — cardmeter decides. Exact patch
   (a-leila): cost.rs gets `LegacyMulForms = 4`, ALL 3 -> 7, SWITCHES 2 -> 3,
   `OFF_BY_DEFAULT = LegacyMulForms`, `from_environment` + `from_values`,
   `enum LegacyForm {Tested, Plain, PlusZero}` and `legacy_mul_form(on, same,
   constant)`; lower.rs inserts the match between `let zero = ...` (:4572) and
   `let az` (:4573), using `float_k(a).or_else(float_k(b))` and returning `m`
   (Plain) or `bin(c, Add, m, zero)` (PlusZero); the RDNA branch :4549 is
   untouched. `f32(0)` here takes bits, so it is +0.0. KEYED 47 -> 48 after
   `LVINUX_MED3_CLAMP` (:113) is required by the coverage test; the churn is
   moot because `lvinux-gpu/build.rs:257-261` hashes all of lvinux-shader/src
   into `LVINUX_TRANSLATOR`. Tests: `legacy_forms_only_where_exact`
   (±1.0/±0.0/0.5/-0.5/inf/NaN/None -> Tested; 1.0000001/-255 -> PlusZero);
   `legacy_mul_forms_are_exact` (256 exponents x sampled mantissas; PlusZero over
   k in {1.0000001,1.5,2,2.5,4,10,255,2047,-1.442695,-2,-1442.695}; fused equal
   except NaN payload; a 2^32 sweep `#[ignore]`); the `0.5 x -min_denormal` case
   (+0 vs -0) that justifies excluding |k|<=1; k==1.0 staying Tested; a
   `lower_valu` wiring test (Plain and PlusZero both drop a select — add a
   test-only `adds` counter or accept the oracle); sabotage: ignore `on`, `>` ->
   `>=`, drop `is_finite`, PlusZero -> Plain (only the counter/bit run catches
   it), `OFF_BY_DEFAULT` -> 0, omit KEYED. Cheap T2 worth including: `max_min`
   with `a == b` returns `r` after the `host_rdna` early return
   (minmax.rs:31-33) — equal operands measured d9978 2/115, dd24 39/63, f22a
   0/209; dd24 saves ~4 ops on 39 sites (~1.1%).
2. **`0c1adfc` crash (our old shape, verified plan)** — three hunks in
   `crates/lvinux-gpu/src/draw.rs`, all missing here:
   (a) `:2653` declares `const PIXEL_SHADER_RESOURCE = 0x80` and `:2672` uses it;
   delete it and call `ensure_state(list, colour as This, SHADER_RESOURCE)` — the
   module const `:194` is `0x40 | 0x80` = 0xC0. 0x80 is pixel-only, and graphics
   root tables are DATA_STATIC across all stages, so a later non-pixel bind sees an
   uncovered state (debug-layer 538, failed `Close`).
   (b) `:2805-2808` gates on `self.last_depth_state`, which is State's own memory,
   not the list's tracked state: a dispatch/copy moves the list's depth state but
   not the field, the next draw compares equal, and skips the barrier. Replace with
   an unconditional `ensure_state` + field write — `transition` no-ops on equal
   state (`host.rs:11716-11721`), one extra lock/hash per draw.
   (c) the `TESTED_DEPTH.set` block at `:2886-2893` runs after `early_textures`
   (`:2827`), so the early pass reads 0 (ordinary texture, not
   DEPTH_READ|SHADER_RESOURCE); move the upstream body to just after
   `let l = &list.list;` (`:2825`), including the compute reset
   (`targets_synced=false`, `last_depth_state=0`) because a dispatch leaves
   `targets_synced` true (`:2781-2785`). No switch. Tests: a bare unit test on a
   `mirror_colour_state()` helper (`== 0xC0`, `!= 0x80`; sabotage -> 0x80), plus
   an `#[ignore]` rig test (mirror scene, a compute dispatch between two draws,
   `LVINUX_D3D12_DEBUG=1`; assert no 538 and no failed Close; revert any hunk ->
   red). No bare-runner test can observe a list state gate — say so, do not fake
   one.
3. **`108884b` crash, one line — verified as a one-variable A/B (a-mem)**:
   `LVINUX_UAV_FOLD` off again — with `=1` a host list failed to close
   (0x80070057 / E_INVALIDARG) 3x in ~11 min on an RTX 5080; with only that switch
   off, none in 47 min over five runs. The commit is one line (the `play` default
   removed); ours defaults it on (`play.rs:147`; the single reader
   `list.rs:1177-1180` takes only the exact `"1"`, used `:1220-1248`, off path
   `:1230-1236`, fold `:1238-1239`; barriers go through `submit` ->
   `barstat::rb` `:1284`/`:1394`). `=0` is the whole A/B (one reader, read once
   per process; release build only — a diag build reads `state.wrote_since_wait`
   on both paths `:1223`; keep `LVINUX_WAIT_SHARE`/`LVINUX_QUIET_WAITS`
   fixed). Failure signature: `host.rs:11339-11343` -> `fail()` `:1512-1536`,
   text "a host command list did not close ({e}): a command recorded into it was
   invalid", `; device removed` `:1517`, `; debug layer` `:1521`, error `:1528`,
   crash reporter/abort `:1532-1535`; item 2 ties the 538 to this. Runbook: the
   launcher applies SETTINGS as process env (`scripts/play-foxhound.ps1:395`,
   after the menu and `-More` merge `:262-268`/`:274-296`; header `:400`). U1
   (fold on): `-Exe <exe> -Res 1440 -Dlss dlaa -Fps 1000 -NoMenu -More
   @{LVINUX_UAV_FOLD='1'}`; U0 with `'0'`. U1 first until the first failed Close
   or >=30 min (extend toward 60 min if clean, against the 47-min control); U0
   the same completed play time; restart the same route/save on a normal exit.
   Greps: `switches:.*LVINUX_UAV_FOLD=`, the failure text above, frame line
   `host.rs:16828-16830`. Decision: any U1 failure -> keep the fold off (the
   one-line change at `play.rs:147`); both clean -> no local reproduction, keep
   the default and record the upstream report; U0 fails too -> not fold-specific,
   go to items 2 and 4. No perf verdict from these runs — fold-off's cost was
   never measured upstream.
4. **`82151f8` close recovery (verified plan)**: ours `fail()`s at
   `host.rs:11339-11343`; any auxiliary list (uploads `resource.rs:6366`, compose
   `compose.rs:817`, thin `list/thin.rs:531-543`) can kill the run. Port upstream
   `closed`/`close_empty_after_failure`: reset with the list's own allocator and
   `None` PSO, then Close empty; refuse after 1000 recoveries or
   `LVINUX_CLOSE_RECOVER=0`; add `test_close_fail()` beside `on_failure`
   (`:1504-1507`) and the `LVINUX_TEST_CLOSE_FAIL` hook. The discarded submission
   is one frame of that list (host-side effects in `:11296-11337` are not rolled
   back — a returned texture missed its copy; glitch, not hang). Tracking needs no
   rollback: `reset()` clears `states`/`deferred`/twins (`:11495-11500`, `:11573`).
   Tests: a rig test that records a valid command, forces the failure, asserts
   close returns and reset succeeds; a child-process test with `RECOVER=0` that
   must abort. Sabotage: remove the empty close -> abort; return true without
   Reset+Close -> second Close fails -> abort. Risk: masks real invalid-command
   bugs — port 0c1adfc and `LVINUX_UAV_FOLD=0` (item 3) first; recovery is the
   backstop.
5. **`533eecf` sampled-slot marks — verified one-line A/B + port detail (a-mem)**:
   ours turns them on in the launcher (`play.rs:138`); the code default is off
   (`lower.rs:995-1005` reads only `"1"`, `sampled.rs:1`), so a plain
   `lvinux run` leaves them off. Translation read site `lower.rs:998-1005`
   (single `sampled_marks_on()`), marking gate `:8620`, body `:8695-8749`
   (`WaveIsFirstLane` :8731-8734, root UAV `SLOT_SAMPLED` :8739, read/compare/
   atomic OR :8742+); runtime `sampled.rs:72-77` (`marks()` None when off),
   startup line `:97-100`, `on_present` `:212`, 5 s counter `:295-314`; cache
   lists it (`shader_cache.rs:103`) but keys it only while on (`:173-179`, stale
   guard `:447`). Upstream: 839 of a frame's 1,231 shaders carry the mark
   (22,093 `atomicBinOp` + 20,679 `waveIsFirstLane`); RTX 3090 native 1440p, no
   DLSS/RT: replay 62.8 -> 52.1 ms, steady 47.6 -> 40.4 and 42.3 -> 37.0, card
   meter 52.2 -> 40.0; ~6.9 of 8.4 ms is pixel-stage (early depth 5.4, early
   reject 2.3, waveIsFirstLane ~1.5); upload peak 10,466 -> 7,520-9,815. Our
   tree lacks only the default flip and 533eecf's per-dx.op `calls` census
   (`census.rs:41-45`). Hot path: #3 moves none of d9978/dd24/f22a; #5 can only
   touch pixel-stage containers that sample a heap-picked texture (gate :8620) —
   d9978 is compute, so at most the ~1.5 ms waveIsFirstLane share; dd24/f22a are
   the plausible movers, and 839/1,231 is upstream's whole-frame census, not
   per-container. Runbook (after item 3, the fold frozen at its verdict): M1
   `-More @{LVINUX_SAMPLED_MARKS='1'}`, M0 `'0'`, M1/M0/M1/M0 on the same
   route/save and warm-up, same stretches; warm each arm (M0 re-translates
   affected shaders — the key includes the switch only while on); greps:
   `switches:`, frame line, M1's startup "texture slots shaders sample are
   marked" (`sampled.rs:97-100`) and 5 s counter, M0 neither. Falsifier/keep
   rule: M0 within run-to-run spread -> keep marks on (the 839-shader claim does
   not transfer); M0 picture differs at the same cuts -> reject M0; M0 wins with
   an identical picture -> one-line port at `play.rs:138`. Upstream figures are
   commit messages, not re-measured here.
6. **`c9fdd42` RT memory — bound the decoded-meshlet-index cache (verified plan)**:
   ours is unbounded — `hwrt.rs:1799` `decoded_ibs: RwLock<HashMap<(u64,u32,u32,bool),
   Arc<DecodedIb>>>`, inserted `:2739`, removed only by VA range in
   `title_memory_freed` `:4535-4538`; no size, age or eviction. The value is one
   committed UPLOAD buffer of `R16_UINT` indices, `tris*6` B, charged by the 64 KiB
   placement unit. Key `(ib_va&!3, icount, vertex_count, flip_winding)`; builds and
   refits use it, rehydrates bypass it. Growth: at most `BUILDS_PER_FRAME=256` new
   keys/frame = 16 MB/frame worst case; the #3706 run (14,763 builds/235 s,
   `:1153-1155`) bounds a streamed-area walk at ~944 MB, so 256 MB can bind. Port
   upstream's `MeshletCache<T>` (get/insert/forget; frame LRU, target 75% of the
   limit, generation guard) at `:1741-1756`; field `:1799` ->
   `MeshletCache<Arc<DecodedIb>>`, init `:2173`; miss path `:2686-2742` (decode
   outside the lock, write-lock re-check, charge `width.next_multiple_of(65536)`);
   `forget` outside the lock so `Arc` drops do not hold it; report line after
   `:1899-1918`. Knob `LVINUX_MESHLET_CACHE_MB` default 256 (`0` = unbounded for
   A/B), cache-neutral (internal GPU memory only). Eviction is live-safe:
   `list.keep` clones the resource into `deferred().kept` (`host.rs:12925-12929`,
   cleared at `:11495`) and `retire_resource` defers drops (`host.rs:1085-1098`).
   Tests: upstream's two, plus an `Arc<u32>` live-read test and a
   `meshlet_charge` 256->65536 / 70000->131072 test. Sabotage: limit `u64::MAX` ->
   bound test red; drop `used_at < frame` -> hot-entry red; drop the generation
   check -> freed-range red; `next_multiple_of(256)` -> charge red. Risk: cold-key
   re-decodes only; output unchanged.
7. **`9a1317f` visual — extend the skip to all non-exact forms (verified plan)**:
   premise correction (a-foxhound) — the "already wide, not re-widened" gate
   predates it and is already ours at `emit/mod.rs:830` (from 9bba2a20) and `:1063`
   (a91133e0). `9a1317f` (2026-11-30, +23/-6, ancestor of sandbar HEAD `9de6e35`)
   instead denies listed programs every non-exact form: folding, deep skips,
   wave-wide branches, approximate local waves, the pair form and the final
   LANE_MASK widen; if no exact form translates they are left untranslated. The
   20 = 13 reflection programs (first group, our `d1486134`, glossy-surface colour
   garbage) + 7 indirect-light screen probes (our `cb696070`); key is the first 16
   hex of BLAKE3-256 of the container (`shader_cache.rs:377-379`), matched by
   prefix (`analysis.rs:353`). The list is byte-identical in our
   `lower/analysis.rs:329-336`; `wide_fallback_skipped()` `:341-356`, whose doc
   `:338-340` still has the pre-9a1317f wording. Patch (DXIL-only, no new switch;
   `LVINUX_WAVE_WIDE_FALLBACK_SKIP` already KEYED `shader_cache.rs:76`,
   `LVINUX_WAVE_WIDE` `:68`): after `:1064` compute `skipped =
   wide_fallback_skipped() && LVINUX_WAVE_WIDE != "1"`; break before `:1068`;
   add `&& !skipped` at `:1163` (local waves), `:1192` (pair), `:1209` (fold),
   `:1219` (last-resort fold) and the keyed guard at `:1237-1239`; update the doc.
   Tests: `with_program` prefix cases (true for `068786c4b7e04851` and
   `0f9382de73901605`, true for `068786c4`, false for d9978's
   `d9978c76c746d809` and empty); sabotage by deleting a list entry and by
   `starts_with` -> `==`; a ladder-polarity helper `!exact && skipped` pins that
   exact forms are still tried. No fixture-free test drives the full ladder —
   rig-only with `LVINUX_WAVE_WHY=1`, say so. No effect on d9978/dd24/f22a (not
   in the 20; 7/7 containers translated with zero WAVE64-RETRY lines). Later
   same-gate commits not included: `a7a7c36` PAIR_FIRST, `4ce2d70` EXACT64.
8. **`1d15a44` visual — revert #2357's integer folds (verified plan, a-foxhound)**:
   `1d15a44` (11-30, "hair scrambled since v2026.11.30.01") reverts merge
   `467a002d` = our own `467a002d`/`482dce1a` (PR #2357), so the code is exactly
   ours, `is_complement` included. Bisect names the `(x >> s) & m -> x >> s` rule
   (fold pass off, `LVINUX_SHADER_OPT=445`, restores hair), but the revert
   removes the whole set. Hunks in `crates/lvinux-shader/src/emit/bitcode/opt.rs`:
   delete `is_complement` :858-881; `Bin::And` :1073-1087 (complement/absorption),
   :1107-1130 (Shl/LShr mask), :1131-1141 (masked OR); `Bin::Or` :1157-1171,
   :1191-1198; shift arm :1228-1245; `Bin::Mul` :1249-1291 back to the
   power-of-two-only form (`(None, Some(c)) | (Some(c), None)` with
   `c > 1 && c.is_power_of_two()` -> outer `Shl` by trailing_zeros); delete the
   test :5037-5224. Measured on the physics-hair shader
   `CS_InterpolateStrands` (`006d583a371f22ec`, our binary under wine, fresh
   cache): fold on removes 17% of IR lines (8,722 -> 7,238) and 22 shift-mask
   shapes; those 22 are algebraically value-preserving, so the arithmetic alone
   does not explain the scrambled hair — the failure is downstream of the rewrite
   (bitcode/DXC/driver) or in a shape this dump lacks; upstream's bisect is the
   direct evidence, port the revert regardless. New pure-Kit test (inverse of the
   deleted one) must be RED on today's tree: the unfolded shapes survive
   (`(x<<2)&3`, `(x>>u24)&0xFF`, `(x&3)>>u2`, `x&~x`, absorption pairs, `(x*3)*6`,
   ...), with `(x*6)*2^31` still becoming `Shl(Mul(x,6),31)`. Sabotage: re-add one
   hunk at a time -> the matching assert goes red (also proves each rule was
   live). No cache work: source edits move `LVINUX_TRANSLATOR`, `LVINUX_SHADER_OPT`
   is already in ELSEWHERE (`shader_cache.rs:1045`); no KEYED/FORMAT change.
   Risk: every program with these patterns loses the peephole; expected small
   instruction increase, correctness (hair) dominates. `4ce2d70` EXACT64 is
   sandbar-only and orthogonal (opt runs after lowering); if ported, land this
   first. No fps number in upstream; measure the panel before/after, do not
   infer one.
9. **`06154a0` early-Z** on sampled-mark-only pixel shaders + batched `block_marks`
   (verified, a-foxhound: +578/-19; no port now, moot if item 5 lands). Two
   parts: (a) `mark_sampled` pushes wave-uniform indices into a deduped
   `Lower.block_marks`, and one `flush_block_marks()` emits a single
   waveIsFirstLane per section end / block loop / `s_barrier` / pixel export;
   (b) post-lowering, a pixel shader is given back `EARLY_DEPTH_STENCIL` when it
   only has the `SLOT_SAMPLED` heap UAV, writes no UAVs, has no real discard, has
   no `DB_SHADER_CONTROL` NO_EARLY_Z bits and the depth test order allows it.
   Ours emits a per-mark `waveIsFirstLane` (`lower.rs:8732`, body :8702-8765) and
   decides early-Z once at construction (:1374-1379); none of `block_marks` /
   `has_heap_uav` / `emitted_real_discard` exists. Take item 5 (marks off at
   `play.rs:138`) as the one-line A/B first; port this only if the A/B says the
   marks stay on (then +108 `lower.rs`, +6 `emit/shader.rs`, +483 tests).
10. `4ce2d70` `LVINUX_EXACT64` (fold refused reflection programs); **`abbe0fe`
    FG snapshot leak (verified)**: not a D3D12 leak — the pool caps at 8
    (`streamline.rs:1696-1697`); the leaked thing is `Deferred.fg_snapshots`
    (`host.rs:4688-4689`), pushed by `keep_fg_snapshot` (`:12931-12933`) and never
    cleared, so after 8 upscalings every `fg_snapshot` is refused ("all input
    snapshots are in flight", `:1721`), `note` pushes no `Noted` (`:1600-1602`)
    and DLSS-G never engages. **IMPLEMENTED (a-mandy, 2026-12-02):**
    `self.fg_snapshots.clear();` in `Deferred::clear` (host.rs:4818, counter
    release :4817), a second release in `Deferred::drop` (:4829),
    `FG_SNAPSHOTS_HELD` (host.rs:1478) incremented by
    `Deferred::keep_fg_snapshot` (:4771), and `held = fg_snapshots_held()` on
    the 120-present `slDLSSGGetState` line (streamline.rs:2993). Test bridge
    `snapshots_after_a_reset` (host.rs:4845) called in the existing WARP test
    (streamline.rs:3573-3576) asserting 0 left and 0 held. Evidence: `cargo
    xwin check --all-targets` EXIT=0 and `cargo xwin test --no-run` EXIT=0;
    WARP initialises under Wine (1 passed, 1186 filtered); sabotage skipping
    only the clear (env-gated `LVINUX_SABOTAGE_FG_CLEAR`) -> `left: 1,
    right: 0` FAILED at streamline.rs:3573, reverted green. The path is only
    reached with `LVINUX_FRAMEGEN_SNAPSHOT=1` (`:1628-1631`). Safe at `reset`
    because submissions are waited (`host.rs:11491-11495`) and the pool keeps
    one ref. DLSS-G only; FSR 3 FG
    never calls `fg_snapshot` (`:1465`). **`52403f5` reflections skip only opaque
    misses (verified one-liner)**: predicate `draw.rs:5172`
    `matches!(... MISS_OPAQUE | MISS_ALPHA)` -> `== MISS_OPAQUE`, plus the doc
    `:5161-5167` and message `:6976-6978`; only `MISS_ALPHA` (`ambient.rs:129-130`)
    stops being dropped. `1a15948`, `0f2cbc4` and `2a1ca7b` are verified in
    item 12.
    **Default-path verdict (audit, a-mandy, 2026-12-02):** the `abbe0fe` leak is
    **opt-in here** — `fg_snapshots_enabled()` requires
    `LVINUX_FRAMEGEN_SNAPSHOT=1` (`streamline.rs:1628-1631`), `play` never sets
    it, the branch is `native_fg && dlss && fg_snapshots_enabled()` (`:1483`),
    and alias mode 2 (sandbar's default that exposed it) is absent; ours is mode
    1 off (`alias_rt.rs:45-50`). Port the 9-line clear anyway as the mode-2
    prerequisite. No other default-path counter/limit blocks DLSS-G or Reflex:
    FG is OFF by default by design (`b4e1b08`; ready-but-off measured 14 vs 20
    fps on a 5070 Ti), so enable with `--framegen 2` or a saved F1 choice, never
    by reverting that commit; the line gate applies only to bare `lvinux run`
    (`line_asked()` `:697-701`, `present_begins` `:2592-2595`; `play` sets
    `LVINUX_THIN=1` `play.rs:57`); Reflex is FG-only by design (`:1270-1273` at
    creation, `:2732-2736` per present, `docs/dlss.md:150-154`); SetOptions/clamp
    is already correct (off passes 1, >2X clamped `:2750-2761`, 8 back buffers
    match); the movie gate is off (`movie_gate()` `:1929-1933`, menu OFF
    `menu.rs:244`) with `9e61270`'s scene fix present; a pegged snapshot pool is
    the leak symptom (`:1599-1603` -> on=false `:2642-2706`); `present_aside` is
    off by default and only a hazard if enabled with FG (`host.rs:15501-15510`,
    own queue not made but `hand` still used `:17403-17405`); FSR cannot steal
    the chain while `FG_READY` (`fsr.rs:516-527`); HAGS/Win10 2004+/RTX 40+ are
    environment gates (`streamline.rs:596-681`).
    **Reflex / default-on audit, part 2 (a-mandy, 2026-12-02):** Reflex is
    plumbed only as DLSS-G's dependency. Functions fetched only inside
    `if plan.framegen` (`:1255-1259`), enabled as `REFLEX_LOW_LATENCY` at
    device creation when `framegen_times() != 0` (`:1270-1273`) and toggled per
    present (`:2732-2736`); options `frame_limit_us: 0`,
    `use_markers_to_optimize: false`, `virtual_key: 0`, `id_thread: 0`
    (`:1286-1299`); all six PCL present markers are present (`:2626-2632`,
    `:2810`, `:2966-2971`). Standalone Reflex is missing entirely: no
    `LVINUX_REFLEX`, `slReflexSleep` absent from `abi.rs`, no stats; the only
    measurement with FG off was slower (25.0 vs 26.8 fps), so do not default it.
    Default-on is blocked by two one-line `play.rs` decisions: (B1)
    `framegen` defaults None (`:251-254`, `:487`) and `settings` sets
    `LVINUX_FRAMEGEN=1` only when asked (`:523-536`), so everything stays on
    the plain chain; smallest fix before `:523`:
    `if o.framegen.is_none() && saved("LVINUX_MENU_FRAMEGEN").is_none() && !o.no_framegen_ready { framegen = true; }`
    (times 2), tests `a_plain_start_is_the_launchers` (`:1689-1715`, update
    `:1701-1703`), a saved-off test, an explicit-wins test, sabotage deleting
    the line; (B2) MFG default is 2X (`:487`, `streamline.rs:2882`, clamp
    `:2924-2927`, menu 2..6 `menu.rs:239`), so 3X+ only via `--framegen 3+`,
    F1 or FORCE_MFG (`:848-856`, Unlocker `:878-881`) — set `times = 3` in the
    same block to default MFG (RTX 40 clamps to 2X with one warning
    `:2758-2760`; 20/30 need the Unlocker). Both carry the `b4e1b08` 14-vs-20
    fps risk, and a supported-but-failing DLSS-G leaves the run on the
    Streamline proxy chain with no plain fallback (`swap_chain_made(false)`
    only at creation `:1399-1411`; `host.rs:17551-17566`) — A/B plus a watchdog
    required. B5 caveat: rearm logic (`LVINUX_FRAMEGEN_REARM` `:3063-3068`,
    `REARM_TRIES` `:3053`, `stuck_step` `:3075-3088`) turns FG off after 90
    presents when unfocused (one frame per present) and back on with focus;
    counters `FG_ON/FG_OFF` `:2791-2807`. Recommendation: land the 9-line leak
    clear now; do not flip defaults before a target A/B.
11. **`3a54b0c` DRED + removal reason + flush (verified plan, a-xmem)** — upstream
    `3a54b0cf`, parent `7da491b2`, cherry-picked from `a5a0f331`; 4 files,
    +104/-13. New `dred_kept() -> (faults, crumbs)`: `LVINUX_D3D12_DRED=0` ->
    `(false,false)`; otherwise `(true, dred_on() || dred_light() ||
    hwrt::requested())`, so the faulting address is kept in every build and
    breadcrumbs only with the diagnostics switches or `LVINUX_HW_RT=1`. Before
    `D3D12CreateDevice` (ours :1752-1769, first creation :1803/:1811/:1818):
    `SetPageFaultEnablement(FORCED_ON)` when faults,
    `SetAutoBreadcrumbsEnablement(FORCED_ON)` when crumbs; `SetWatsonDumpEnablement`
    untouched. `fail()` (`host.rs:1512-1536`) logs the failure line with the
    reason first (move the `; device removed: {e}` text in), then always calls
    `log_removal_context()` (`:1320-1330`, loses its `trail_on() || dred_any()`
    gate), which now prints the reason and "(faulting address kept X, breadcrumbs
    kept Y)". `hwrt.rs`: local `name()` gated on `dred_kept().0` after
    `create_default_buffer` (:2026), naming the empty TLAS (:2209), each
    scratch/work lease (:2280-2281) and each per-console buffer in
    `alloc_or_reuse_as` (:2531-2533); a Build/Copy trail line in `execute_op`
    after the `_span` (:4442-4446); do not widen `host::name` (:3413-3443, it
    feeds `book`/`replay`). `lvinux-core/logging.rs`: `QUEUED`/`WRITTEN`
    counters (:41, `Line::drop` :73-76, write :107-108) and `pub fn flush(most)`
    (:117); `d3d12x.rs:137-144` calls `flush(2 s)` after `log_crash` (:139),
    before `TerminateProcess` (:142). Under vkd3d-proton HEAD `55a2e43b` the
    settings object exists but all three setters are FIXME stubs
    (`libs/d3d12core/debug.c:85-101`) and there is no device-removed-data
    implementation (`include/vkd3d_d3d12.idl:5987-5988` only), so DRED itself is
    a no-op under Proton: the info line overstates and `removal_data` stays
    empty; `GetDeviceRemovedReason` works (`libs/vkd3d/device.c:7206`, set on
    `VK_ERROR_DEVICE_LOST` :11151), so the reason + always-on context + flush are
    the value there. Cache-neutral (device state, never in `KEYED`). Tests:
    deterministic bare-runner `flush` (same-file statics; sabotage invert
    `WRITTEN > target`); DRED data rig-only (force removal: `DRED=0` must drop
    the faulting address and say kept false; delete the flush -> last lines can
    vanish); the trail is already covered by `host.rs:18924-18934`. Risk:
    breadcrumbs are the expensive part (~1,100 lists), keep them
    diagnostics/HW-RT only; name calls are per created hwrt buffer, not per
    frame (leases reuse); the <=2 s flush is fatal-path only.
12. **`1a15948` / `0f2cbc4` / `2a1ca7b` verified (a-xmem)** — all three port, in
    this order: `2a1ca7b` (4 lines), `1a15948` (with its fallback), `0f2cbc4`
    (measure before defaulting on).
    (a) **`2a1ca7b` KEEP_SHOWN=2**: the feature already exists — levels 0/1/2/
    `checked` (`descriptor/host.rs:7564-7578`), `keep_checked` :7592-7595,
    `kept_meanwhile` :7604-7614, `CHECKED` counters :7600, `ab::pick` ->2/0
    (`ab.rs:33-45`). The commit is only a 2-line comment + `("LVINUX_KEEP_SHOWN",
    "2")` in the `play` SETTINGS block (ours `apps/lvinux/src/play.rs:55-95`,
    absent). Caveat: at 2 the `Kin::Moved` path skips the 4 KiB begin/end check
    (`:7594`), trading a wrong-texture/rainbow frame for zero stand-ins (doc
    :7587-7591); scope is the play path only (`lvinux run --execute` ignores
    SETTINGS). A/B `=2` vs `checked`/`1`; falsifier: stand-in counters
    (`descriptor/host.rs:4605`, `:202`, `:383`) fail to reach ~0, wrong-texture
    frames, or `CHECKED[1]` climbs.
    (b) **`1a15948` mesh-link default on — only with the PSO fallback in the same
    change**: flips `LVINUX_MESH_LINK` to on unless `"0"` (ours is opt-in,
    `mesh_link.rs:13-15`); the second half stops aborting PSO creation when the
    signature link fails (upstream post-image `pipeline/host.rs:777-807`: link
    closure, `linked = link().inspect_err(warn)`, translated pair on failure).
    Ours hard-fails: `pipeline/host.rs:817` gates on the flag and `:829`/`:833`
    end in `.ok()?` inside `HostPipeline::new` (:517), dropping the PSO. With the
    default on that would lose mesh draws for the 71 oversized programs
    (65-71 scalars = 33,280-36,352 B, 85 pairs). Existing pieces:
    `MESH_OUTPUT_LIMIT = 32*1024` (`container.rs:119`), `mesh_output_bytes`
    (:124), detection `mesh_link.rs:18-46`, lane-clamp fallback
    `lower.rs:5701-5711` (`LVINUX_MESH_OUTPUT_STRICT` :5708); the switch is
    already in `shader_cache.rs:91` and translation does not depend on it
    (`pipeline.rs:254-266` rebuilds from cached DXIL; gate :286-288). Port ~35
    lines at `pipeline/host.rs:812-842` + 3 in `mesh_link.rs` + comment refresh;
    optional tests `mesh_output_bytes_at_the_limit` / `..._round_the_maxima_up` /
    `oversized_mesh_outputs_fit_linked_at_the_title_maxima` (ours has none).
    A/B today `=1` vs unset (after flip `=0` vs unset); falsifier:
    "mesh signature link failed: the pair as translated" or
    `refused::failed("mesh", ...)` (`pipeline/host.rs:854`) with link on, Tally
    regression (`translate.rs:386-387`), or visible geometry loss against `=0`.
    No d9978/dd24/f22a movement.
    (c) **`0f2cbc4` PRESENT_PACE — machinery only; default decided by A/B**:
    absent entirely (no switch, no `pace` module). New 251-line `host/pace.rs`
    (mean over 8 gaps, SHARE 0.97, hold <= 0.6 mean, LEAST 1 ms, NO_FRAME
    250 ms, `lvinux-pace` thread calling `Host::show_held`, 5 s stats, three
    pure tests); present changes: `Presenter.pace` field, held flush after
    `let p = presenter.as_mut()?;` (`host.rs:17003-17015`) before the
    `present_aside` wait (:17017), extract `Presenter::show(frame, presenting,
    own)` from the tail (:17384-17428; our `Presenter` :16043-16075 has no
    `smooth`/`flicker` fields, so adapt it), `pace.shown(...)` after
    `fsr::presented`, `Host::show_held` before `drop_presenter` (:17439),
    and gate the call on `pace::on() && presenting.is_none() && p.own.is_none()
    && !present_aside::on() && !streamline::swap_chain_proxied() &&
    !fsr::live_swap_chain()`; add `swap_chain_proxied()` (static at
    `streamline.rs:294`, no accessor), `mod pace;` is free in `:7518-7537`.
    Upstream on a 4090 at 37 ms: >=10 ms readiness gaps 76% -> 16%, p95 64.2 ->
    46.7 ms, mean 37.5 vs 37.3. It cannot lift fps and only delays early
    presents (up to 0.6 mean); our frames are card-bound. Port the machinery,
    default on only if the gap share falls with no mean regression, else
    `asked_for!` default off. A/B two runs (`=0` vs unset, switch read once);
    falsifier: mean fps falls beyond our run scatter (6.7/4.8/1.7 fps) or the
    gap share/p95 are flat. No hot-path movement.
Already present: `4b2d450`, `94a3a32`, `a02ec24`; `e9baab3` effectively; `471344c`/
`5d474b4` different shape; `ec4bded` not found.

### R15. HW-RT fixes missing from our dakisback2 port (a-leila)
Clone HEAD `f8d48a9` (2026-12-01); our credits name `61e389e0`+`5f55bca8`, which do
not exist in that repo — the actual originals are `ecc49d5b`+`72f8316a`, so
`72f8316a` is the baseline (26 commits after it; 5 touch hwrt/rayquery). Ranked:
1. **`501763b` wave32 guarded-uniform fix — optional, not the ghosting fix
   (verified plan, a-foxhound).** Premise corrected: our tree ALREADY takes an exact
   wave32 path for the shader the commit names. `c2caea83` (ours, 2026-11-28,
   `WidenMode::SafeSingleWave`) names `CS_GenerateShaderBinOffsets`
   (`#8dd8d739047fe557`) and records 269 overlapping shader-bin intervals -> 0 over
   ~900 compute shaders in two full runs; the ladder tries widen before the
   approximate rung for single-wave64 compute (`emit/mod.rs:1050-1064`,
   `LVINUX_SAFE_SINGLE_WAVE` KEYED `shader_cache.rs:105`; approximate rung
   `emit/mod.rs:1169/:1176`). So `501763b` buys a cheaper (no widen barriers),
   more general exact form — it removes the `lower.rs:10549-10560` refusal
   ("a first-lane read where not every lane runs", off `LVINUX_FIRSTLANE_OWN`
   shortcut `:10551`) — for this class of guarded-uniform first-lane shaders.
   First check before any port: rig run with `LVINUX_WAVE_WHY=1`, grep the shader
   hash's form line; "wave-wide branches" means SafeSingleWave is doing the job.
   If ghosting persists today with SafeSingleWave on, the cause is not this fallback
   and `501763b` will not fix it. Port subset a+b+c only:
   a. guarded pure-VALU chains + `uniform_raw` + `guarded_firstlanes` +
      `dead_when_guard_false` — `analysis.rs`: thread `p`/`waterfall_reads`
      through `:111`; branch test `:154` (`all(|a| matches!(a, Atom::Uniform(_)))`
      -> fork's match with `Atom::Lane(v) => uniform_cmps.contains(&v)`; our
      `Atom` `structure.rs:37`, `bools.support :139`/`meet :272` exist);
      `branches_around :177`; `lane_uniform :459` (signature + `(same,
      guarded_uniform, guarded_firstlanes)`, replace the guards skip `:540` with
      the fork's guarded-VALU/guarded-firstlane branch: same-block guard,
      `g == gx || !st.bools.meet(&[(g,true),(gx,false)])`, single-dword VGPR dst,
      no dpp/sdwa/mbcnt/cmpx/cmp/lane); add `is_uniform_srv_source` and
      `dead_when_guard_false` beside it. `lower.rs`: fields after `:538`; compute
      once beside the `:1804-1812` call; `get()` top `:3041` returns
      `uniform_raw[v]`; `write_placed() :5481` captures the pre-select `x` before
      the select and clears/restores `use_uniform_raw` around it; `valu() :9303`/
      `valu_op :9513` set `make_raw` when a written VGPR is `guarded_uniform`;
      `v_readfirstlane_b32 :10528` fork arm BEFORE the generic one and before
      `:10551`. Keep our SRV arm stricter than the fork: gate it additionally on
      our `!wrote_before && !blind && !cache.glc` (`analysis.rs:644-650`).
   b. `is_uniform_srv_source` — an unguarded read-only SRV load at a uniform
      address is wave-uniform (the commit's shader needed it).
   c. scalar-only `v_cmp_*` fixpoint in `lane_regions` (`analysis.rs:84/:91`,
      after regions are built, as `wave32.rs:55`): GFX10 has no scalar FP compare,
      so uniform float tests are `v_cmp_*` + `s_and_b64 vcc, exec`; proving their
      branch atoms uniform preserves all-lane exchange blocks.
   d. EXCLUDED: the rayquery cross-query Near+Far hit attributes / guarded old-dst
      VGPR forwarding / `rq_merge_phis` — a separate fix, not this path.
   Tests (harness matches: `wave64_tests.rs:101-133` `lowered(native,p,wide,
   host_wave)`): `guarded_uniform_firstlane_in_divergent_branch_lowers_exact_and_
   runs_on_wave32` (synthetic lane-63 read, divergent branch, v_cmpx/s_and_saveexec
   guard, guarded chain, guarded store; dxil.dll validation; asserts lowered()
   plus 2*s1+63+lane); `scalar_only_fp_compare_keeps_all_lanes_for_wave64_exchange`
   (`v_cmp_le_f32 s[2:3]` + `s_and_b64 vcc,exec` + `s_cbranch_vccnz`; 63 with
   s0=1.0, 0 with -1.0); unit case `all == [true,true,true]` for the scalar
   encoding in `lower.rs` tests; the cached `#8dd8` fixture env-gated
   (`#[ignore = "wants the cached containers"]`, never a silent skip).
   Sabotage: (i) drop guarded-chain tracking -> test 1 `Err("a first-lane read
   where not every lane runs")`; (ii) `dead_when_guard_false` -> false -> red;
   (iii) drop the `uniform_raw` capture -> red at the readfirstlane arm; (iv)
   revert the `Atom::Lane` match -> test 2 + unit red; (v)
   `is_uniform_srv_source` -> false on an SRV variant -> red.
   Risk: a wrong guard-implication/liveness result miscompiles instead of
   refusing; keep `dead_when_guard_false`'s reader rules verbatim (same block,
   pure scalar ALU, or guarded op whose guard implies g; no barrier/sendmsg/
   branch/EXEC write), run the full wave64 suite plus `1d15a44`-style A/Bs.
   Plumbing: `all_lane_blocks` call sites `lower.rs:1496/:1592/:1650/:1819/:2426/
   :5640/:5892/:10349`, `lds.rs:2530/:2552/:3271/:3289/:3681`, `mod.rs:1753`,
   `wave64_tests` `:670/:861/:1005/:1185/:1323/:3022`; any source edit moves
   `LVINUX_TRANSLATOR` and invalidates the shader cache. No new switch upstream;
   if one is added it goes into KEYED (`shader_cache.rs:67`, 47 -> 48) with the
   coverage/ELSEWHERE test.
2. **`5485daf` rayquery lifting (verified plan, a-leila)** — `expand_ptr_vals`
   follows v_mov/s_mov only for explicit reads, never implicit old-dst overwrites;
   SAT-disjoint `is_only_implicit_or_disjoint_outside`; DeadZero live-outs keep
   the pre-loop VGPR. Source `/home/sanjxz/vic-research/dakisback2` `5485daf`,
   unchanged at HEAD `f8d48a9`; our `rayquery.rs`/`structure.rs` regions are
   byte-identical to its parent, so it applies as a port, not a rewrite. Ordered
   hunks (ours; apply bottom-up — shifts above H5 are +5/+10/+141/+7/+3): H6
   `rayquery.rs:5879-5884` add `ui.reads.iter().any(|&(reg, rv)| rv == v &&
   is_explicit_read(ui, reg))` + comment (standalone, +7); H3 `:4638-4643` and H4
   `:4684-4689` pass `(ir, st, header, ...)` and push `(v, DeadZero, vgpr_hp)`
   with `vgpr_hp` `Some(hp)` only when `ir.def_phi`'s phi reg is `Reg::V(_)`; H5
   replace doc+fn `:4922-4963` (42 lines) with `5485daf:rayquery.rs:4882-5064`
   (183 lines) renamed `is_only_implicit_or_disjoint_outside`; H7 `:6875`
   `DeadZero => init_phi.and_then(|hp| self.i32_of(hp).ok()).unwrap_or(zero)`;
   H8 `:7306/:7309` destructure `init_phi`, merged = zero for `IterOverflowZero`
   or `DeadZero` with no `init_phi`, else phi(rq_v@done, init_v@entry) (`:7296`
   unchanged). H3-H5 need row 3 first; H7/H8 are inert until H3/H4 produce
   `Some`. Tests: D1 expansion `5485daf:rayquery.rs:7722-7750` (sabotage H6's
   explicit-read guard -> red); D2 disjoint `:7751-7785` plus an added
   `st.reach[1] = Bool::TRUE` second call to force the `sat_under_atoms` path
   (sabotage: `sat_under_atoms` -> true -> the st2 assert red). Sibling tests:
   the new fn / `expand_ptr_vals` / `IrIndex` go `pub(in crate::emit)` (precedent
   `emit/intersect.rs:39`) or test inline at the file end. Dumps: only `f22a`
   (5 bvh sites) can exercise it (d9978 zero bvh ops, dd24 none documented), and
   all 14 RQ programs already lift (`hdr.md:230-231`), so expect 14/14 + valid,
   not a count change; the observable is a DXIL A/B, or a lift delta only if H6
   mis-expanded here. No switch/KEYED change. No pure test for H7/H8 (the fork
   has none either; needs a synthetic Template-B query with a DeadZero VGPR
   live-out).
3. **`5485daf` BDD memoization (verified plan, a-leila)** — exact
   `sat_under_atoms` (memoized O(|BDD|) ROBDD satisfiability under fixed atoms)
   and `implies_atom`, both pure `impl Bools`. Do this row first: it is purely
   additive — `meet`/`meet_seen`/`MAX_MEET` are untouched — and row 2's H5 calls
   it at compile time. Copy verbatim `5485daf:structure.rs:250-359` (110 lines)
   into `structure.rs` after `:281` (between `meet_seen` and the `:283` doc);
   append the deep-diamond test `5485daf:structure.rs:2322-2354` before the
   closing brace at `structure.rs:2016`. `implies_atom`'s only 5485daf caller is
   the LDS single-thread check (`lower/wave.rs:561`), not part of this port;
   public via `pub mod structure`, so landing it uncalled is dead-code clean.
   Sabotage: `sat_under_atoms` body -> `meet_seen` -> the `{phi:true}` assert
   goes red (meet exhausts MAX_MEET on the 22-layer diamond and calls it
   satisfiable); ignoring `fixed_vars` -> red; dropping the `!` or swapping lo/hi
   at `v == target_v` in `implies_atom` -> the implication asserts red. Shared
   API exists here: `Bools{nodes,ids}`, `Meets`, `meet_seen` (:279), `node` (:133).
4. **`b475d6c` SM6 remap — IMPLEMENTED, verified, uncommitted (a-leila,
   2026-12-02).** cs_5_1 -> cs_6_0; `gs_matched` and both group barriers gone;
   `found` hoisted outside the bound lanes; `record_stats` is a 5th root constant
   (`num32BitConstants=5`, `hwrt.rs:1466/:1476`; dispatch `:3831-3833/:3853`,
   same `STATS[2]` gate `<=5 || %600`); missing-key `InterlockedAdd(4,...)` +
   `Store2` gated; end is `WaveActiveCountBits(found)` + `WaveIsFirstLane()`
   under `record_stats != 0` (`:1566-1573`); `not_ready` word-16 atomic kept as
   before and currently unobserved (the log reads only words[0..4]) — left
   ungated; decide from a live capture. The 5th constant was chosen over
   repurposing `stamp` (per-TLAS LRU mark written `:1528`, read back `:1118`);
   1/3/5 root constants already pass the same API (`indirect.rs:1783`,
   `ambient.rs:894`, `host/upcheck.rs:193`). Test asserts cs_6_0,
   `WaveActiveCountBits(found)`, no `gs_matched` and no group barrier
   (`:4716-4722`). Evidence: `cargo xwin check -p lvinux-gpu --lib` green;
   xwin clippy `--all-targets` and `--all-features` green; `wine
   lvinux_gpu-*.exe hwrt::tests` 19 passed 0 failed; sabotage `(uint)found`
   turned `:4719` red; extracted HLSL compiles with dxc `-T cs_6_0` under both
   `-HV 2018` and default.
5. **`b475d6c` batched postbuild — IMPLEMENTED, verified, uncommitted
   (a-leila).** `emit_postbuild_batch(items)` (`hwrt.rs:4034-4152`): collect
   entries, then one UAV->COPY_SOURCE / COPY_SOURCE->UAV pair per <=4096-slot
   chunk at 16-byte pb offsets; `told` kept per item so the `postbuild_answer`/
   WriteBufferImmediate Size branch is unchanged; pool.postbuild 4096 -> 65536
   (`:2105`, `SLOTS = 65536/16` `:4101`); wave caller batches the whole wave
   (`:2806-2822`), TLAS caller wraps its single item (`:3941-3945`). No unit
   test (the fork has none); the check is a live BLAS wave / card time. Row 6
   (`is_uav_dirty`/`note_uav_clean`) deliberately not ported.
6. Optional: `b475d6c` skips hwrt UAV barriers when no UAV write since the last
   (`is_uav_dirty`/`note_uav_clean`); we have only `LVINUX_UAV_FOLD`
   (`list.rs:1177`). Port only if hwrt shows in `LVINUX_CARD_TIME`.
Already ours: `501763b`'s rayquery half, `6b0d6b7` (pure split), `1266f92`
(diagnostics only). Falsifiers: synthetic tests for rows 2/3; rows 4/5 are now
landed and their check is a live RTAS capture and card time.

### R16. GitLab fork sweep — new items beyond our tree (a-mandy, 2026-12-02)
The sweep's "ours" column was checked in the GitLab fork (`main 4244768f`), not
this checkout (`perf/parity 6ae4b202`); both headline translator "gaps" are already
here — fixed-trip pixel loops (`emit/lower.rs:14757-14776`, `lower/trips.rs:13`;
commits 1d536280/04ad9975) and cube arrays (`emit/lower/cube_array.rs`; bb81cda3).
Also present: PLANE_SAME (`texture.rs:250`), PLANE_PIN fast path (`:1840-1841`),
FAULT_ASK (`watch.rs:2078-2081`), async BURY_ASIDE (`host.rs:1106-1147`, test
`:1213`), SMALL_COPY (`safecopy.rs:32,455`), THIN_THREADS (`list/thin.rs:492-500`),
STATIC_SAMPLERS (`pipeline/library.rs:358-365`), CARD_BATCH (`host.rs:4465`),
RANGE_MEMO (`shadow.rs:3892`). Ranked new items — every number below is the fork's
own, on an RTX 5090 eGPU under GE-Proton11-15, not reproduced here; re-check each
landing before porting:
1. **WINE_MAP + WRITE_TRACK** (fork `6b246e0`/`16b3517`/`4d727e6`). Measured
   (RTX 5090 eGPU/GE-Proton11-15, build 739ee3c): +6.5% fps, p95 -8.3%, picture
   unchanged; WRITE_TRACK separately protect 367 -> 94, faults 369 -> 80 a frame,
   preparing 33.2 -> 27.9 ms, copies not rising. Premise corrections (a-mandy, our
   tree): the title show/hide is **not** `inplace.rs`/`port.rs` — it is
   `lvinux-hle/src/modules/xmem.rs` (`show_as` :3051, `unmap` :3203, `split`
   :3033, `one_placeholder` :2294, `title_virtual_free` :3965); `inplace.rs:1172`
   is a memory-classification check; `watch.rs:2078` is `fault_asks()`; the guard
   sites are `placeholder` :2509, `is_view` :3457, `readable_view` :4193; and no
   `wincount.rs` port is needed — the counter already exists (`MAPPING` :1756,
   `map_costs` :1766, `counted` :1796, printed in the `M` line under
   `LVINUX_DSTORAGE_LOG`). What it does: rewrites the HLE memory imports, not NT
   syscalls — a placeholder reservation becomes `MEM_RESERVE`
   (`XMemVirtualAlloc:370/:404-414`), the section gets a host fd via
   `wine_server_handle_to_fd`, `show_as` does libc `mmap(MAP_FIXED|MAP_SHARED)` at
   the title's address plus `VirtualAlloc(MEM_COMMIT)`, `unmap` does
   `VirtualFree(MEM_DECOMMIT)`; libc is located through /proc and its dynsym
   because Wine's syscall dispatch only lets libc issue syscalls. It lives in
   lvinux-hle because that is where the handles and XMem implementations are; the
   GPU crate gets `title_view_space` notifications. WINE_MAP lands alone (~560
   non-test lines + xmem hooks); WRITE_TRACK is a separate ~1,400-line layer
   (`linux_abi.rs` 1,250; userfaultfd WP_ASYNC + PAGEMAP_SCAN). Prerequisites
   verified on the CachyOS runner: ntdll exports `wine_server_handle_to_fd`,
   `wine --version` = wine-11.0, syscall-user-dispatch strings present; kernel
   7.3.6 has USERFAULTFD/RWP/PAGEMAP and `vm.unprivileged_userfaultfd=0` still
   allows UFFD_USER_MODE_ONLY; vkd3d 3.1.0 is irrelevant. Minimal slice: (a) GPU
   view book near `watch.rs:4528` + the three checks + the `inplace.rs:1172`
   inert hook; (b) `wine_map.rs` WINE_MAP-only, `mod wine_map;` after
   `pub mod xmem;` (`mod.rs:51`); (c) the xmem hooks, `Section fd`, show/hide
   books. A/B `LVINUX_WINE_MAP=1`, soft/lazy views off, `LVINUX_DSTORAGE_LOG`;
   3 runs/arm, 60 s after warm-up. Falsifier: `MAPPING[11]/[12]` unchanged -> the
   direct branch never ran; if `copy_mb`/refresh jump, the classification is wrong
   (Belobug #478) — do not ship. Success: map calls fall from 3,000-5,500/s toward
   ~13/s, p50 +6.5%, p95 -8.3%, picture unchanged; map_n falling with flat fps is
   "no gain on this build". Size ~1,100 lines, mostly tests. map/unmap is CPU-side
   so the win is not GPU-specific, but wine-11.0 differs from GE-Proton11-15 —
   `probe()` passing is the gate and the magnitude must be re-measured here.
2. **PACKED_STORE (exact port plan, a-leila)** — upstream `033c372c`, fork
   `d8f9274`; fork helper `lower.rs:7513-7555`, store `:14090-14110`, test
   `dxil_tests.rs:43-62`; on by default there. One word assembled from bit fields
   and stored to all four channels must be `textureStore.i32`; through `.f32` an
   R9G9B9E5 word whose bits read as NaN came out 0 on NVIDIA = black splotches.
   Ours always converts four regs and emits `.f32`; insert after the counter
   branch `:12793-12831`, before `let mut vals` at `:12833` (roadmap's old
   `:12833-12864` was the float store that follows). Insert
   `fn packed_word(&self, inst, reg) -> Option<Value>` after `is_counter`
   (ours `:3322-3340`): read the store's four data VGPRs, chase up to 8 chained
   `v_mov_b32` copies back to one SSA `Value`, all four must agree, and its
   unique writer must be one of `v_or_b32`, `v_or3_b32`, `v_lshl_or_b32`,
   `v_and_or_b32`, `v_bfi_b32`, `v_perm_b32`, `v_alignbit_b32`. Hunk: if
   `!*d16 && packed_store_on() && let Some(word) = self.packed_word(inst, reg)`,
   emit `textureStore.i32` with `(kind | 0x1000 | rov, 0x405)` — the four-channel
   UINT tuple, not the float `props` `0x409` — with `i32_of(word)` x4 and dmask
   `0xF`, and bypass `scrub_nan` (`:12856-12860`), which would corrupt a
   NaN-reading word. Switch beside `sampled_marks_on` (`:985-1008`):
   `LVINUX_PACKED_STORE=0` off, default on, plus the `PACKED_STORE_HERE` test
   thread-local. `shader_cache.rs:67` KEYED 47 -> 48 (add
   `"LVINUX_PACKED_STORE"` near `:104`); the coverage test fails without it and
   `translation_fingerprint` picks it up automatically. Tests in `lower/tests.rs`
   (helpers `lower_with` :370, `root` :509, `INSPECT_OFFSETS` :10-13): packed
   word 0x7F800001 -> exactly one `dx.op.textureStore.i32`, zero `.f32`, hook
   taken; negatives each 0 i32 / 1 f32 — switch off, `first_only` (one channel
   differs), `moved` (word moved in, not assembled), and a d16 store
   (`0x8002_0300`) that catches dropping `!*d16` (the fork's test omits it). GPU
   readback test after `size_tests.rs:307-341`: `View::UintTextureUav(1,1)` +
   `View::Texture(1,1)` must read back 0x7F800001 (through the old float store
   NVIDIA returned 0). Sabotage: remove the hunk / flip the default -> main;
   drop the four-way equality -> `first_only`; drop the ASSEMBLY filter ->
   `moved`; drop copy chasing -> main; drop `!*d16` -> d16; omit KEYED ->
   coverage; force the float store -> readback. Risk: the recognizer is
   type-blind — a genuine float value assembled by one of the seven ops and
   broadcast to all four channels goes out as UINT against a possibly float
   view (bits land identically; D3D12 typed-UAV mismatch is undefined and the
   debug layer may flag it). The fork ships it on after fixing visible
   splotches; the switch is the escape hatch. The counter branch returns first
   and `dmask != 0xF` errors there, so only non-d16 4-channel stores reach the
   check; the number of stores emitted is unchanged, only the intrinsic. Our
   KEYED is 47 entries, not the fork's 49.
3. **ANTI_FLICKER** (SlaktarnVI `dd0bd32`; verified, a-foxhound). The 1x1
   R8G8B8A8_UNORM stand-in writes 0x80 to all four channels (`descriptor/host.rs:511`,
   doc `:490-497`) — alpha 0.5, which flips alpha-tested foliage and makes distant
   trees flicker. Port: a pure `neutral_fill(opaque: bool) -> u32` returning
   `0xFF80_8080` (RGB 0x80, alpha 1) or `0x8080_8080`, filled into the 256-byte
   buffer by a 64-iteration dword loop, gated by `LVINUX_NEUTRAL_OPAQUE` (on
   unless "0", `crate::toggled!` as at :11668); reword the docs to RGB/alpha.
   No consumer reads the value (`copystat.rs:1173` mentions the switch in a stats
   description only); not a translation input, no KEYED/cache change, no play
   default. **IMPLEMENTED (a-shader-rt):** `neutral_fill(opaque)` in
   `descriptor/host.rs` (0xFF80_8080 / 0x8080_8080), 64-dword fill of the
   256-byte stand-in gated by `LVINUX_NEUTRAL_OPAQUE`, docs reworded to
   RGB/alpha. Test `the_neutral_stand_in_is_opaque` passes under Wine (1
   passed); sabotage the true arm to `0x8080_8080` -> red (`left: 2155905152,
   right: 4286611584`); windows-target xwin clippy/check green. No fps claim.
4. **TWIN_BIAS** (mandy `1bb188cf5`/`de66085aa`, GitLab `3efc135`; verified plan,
   a-mandy; `LVINUX_TWIN_BIAS=1`, off otherwise). Unaligned 16-byte twins keep
   the bytes before them (`from = start & !15`, bias 0..12, multiple of 4) instead
   of going null; the shader adds the bias to every raw offset. Premise: the
   measured claim is the counter (165-726 null twins/frame -> 0 on an RX 6800, up
   to ~1,100 biased); the distant-trees fix is inferred, not visually confirmed.
   Under vkd3d-proton `move_raw` fails, so every unaligned twin is null here —
   this is a live visual fix for Proton, not just AMD.
   Host (`descriptor/host.rs`): `TWINS[3]` -> `[4]` :6684; thread-local
   `TWIN_BIAS` + `take_twin_bias`/`with_twin_bias`/`settle_twin` after :6685;
   replace the two inline null branches at :6852/:6976; `make_at` :5390 writes
   the biased stride word before `stand_in`/`put` (the `de66085aa` publish-order
   fix; do not keep the current `write_stride` at :5399 after `put`/`twin_made`);
   `make_listed` :5429/:5449; fast path
   :6112; clear at `make_twinned` :7212. `descriptor.rs:970-981` counter line;
   `shader_cache.rs:67` 47 -> 48 + the name at :114 (KEYED).
   Translator: `emit/shader.rs:36-37` `VIEW_BIAS_SHIFT=24`/`VIEW_BIAS_MASK`;
   `twin_bias_on()` after :321; `emit/lower.rs` fields :482/:1788, `raw_twin`
   :8886, `twin_bias_of`/`twin_handle`/`add_bias` after :8914, `handle` arms
   :8768-8869, every raw load/store/atomic through `buffer_op` (full list in
   a-mandy's report; incl. `emit/intersect.rs:519`), constant decision :7975,
   `cbuffer_dword` :8132, `slot_stride` :9084, straddle clamp :13814,
   `emit/descriptor_data.rs:445`. **Do not copy the GitLab `settle_twin`
   verbatim: its `staged(false,1)` predates our `beside(twin)` fix (:6693,
   comment :6686-6692) and would regress the off path to null for every unaligned
   list-view twin.** Off stays byte-identical (guard the straddle clamp and bias
   reads with `twin_bias_on()`); bias values are descriptor data, so one
   translation serves 0/4/8/12. Tests: host packing, the lower switch test
   (`lower/tests.rs:370` style), GPU `emit/twin_bias_tests.rs` (assert `ran > 0`,
   no silent skip), mandy's sentinel/wrap and `listed_raw_tests`; sabotage each.
   A/B: the `raw twins ...` INFO line — off L=unaligned, on L->0 for
   `by % 4 == 0` with B rising; sub-dword twins stay null by design. Publish
   order and the `0xFFFF_FFE0` sentinel clamp (port the code, not the message's
   `0xFFFF_FFF0`) are the correctness-critical parts. ~100 core lines.
5. PAGE_ASK (LVInux-Neo): 17 -> 3 ms title fault time a frame, ~20 lines, but
   their own notes say do not port now (mandy measured no gain); our FAULT_ASK is
   the other fault fix and already default.
6. **TEXTURE_LOOK_MS (verified, a-mandy; revictory `draw.rs:7413-7443`,
   :7464-7483, branch :3390-3405; GPL-3.0-or-later)**. Ours computes the cap in
   frames: `draw.rs:4331-4340` `most = (4000 / took).clamp(16, 256)` where `took`
   is ms since the previous pass — the pass runs several times a frame, so `most`
   is almost always 256 frames (9.5 s at 27 fps; the revictory comment records
   13-18 s at 14-20 fps). The wait metric is not in `texture.rs`: `SERVED`
   (`descriptor/host.rs:2758`, `note_served` :2551-2570; printed
   `host.rs:16612-16627`), frames-since-write with a max. Relvinux makes the cap
   time-based: `look_ms` reads `LVINUX_TEXTURE_LOOK_MS` (>0 ms; else
   `LOOK_CAP_MS=1000` when `LVINUX_TEXTURE_LOOK_CAP` is on, default), then
   `most = (ms / frame_ms).clamp(1, 256)` with a mean-ms/frame helper
   (`frame_ms`, absent here). Port ≈45-50 lines because `frame_ms` must be added;
   opt-in `LVINUX_TEXTURE_LOOK_MS` first, default-on LOOK_CAP only after an A/B.
   It is a behaviour change, not just a metric (their data: nine in ten waited
   slots' last look found memory, and looks are cheap, ~1,000/frame with 1-3 ms
   of uploads). Falsifier: with `LOOK_MS=1000` (or LOOK_CAP on), `SERVED[5]`
   max/mean unchanged, or texture-pass time rises without waits falling -> the
   look cadence was not binding (notices bring memory) and it buys nothing;
   grey-stand-in latency is the visual check. The Looked/Noticed histogram
   (`texlate.rs`) is optional extra; `SERVED` already gives the frames side.
7. **View-notice cluster 3/4 (verified in our tree, a-mandy; ~60-80 lines)**.
   Both bugs are present, confined to the `PAGE_WRITTEN` path. (3) Dropped
   notices: `page_written` (`descriptor/host.rs:1053`) clears all ranges at
   `MOST = 1 << 15` (:1058, :1070-1073) and never revisits them. (4) First heap
   wins: `texture_slots_page_written` (:4027) does `mem::take` (:4028), so the
   first `HostHeap` consumes every notice (one heap per shader-visible view heap,
   `descriptor.rs:144-154`); the `REMAPPED` path already has the correct per-heap
   cursor (`remap_cursor` :290, `refresh_remapped` :3944-3990, `RemapQueue`
   :1082-1195). Unified fix: make `PAGE_WRITTEN` a `Mutex<RemapQueue>` (record
   instead of push/clear), add `page_cursor: Mutex<u64>` to `HostHeap` beside
   `remap_cursor` (:290, init :3483), and in `texture_slots_page_written` take
   `snapshot(*cursor)`; `None` (the heap lagged past evicted ranges) -> full
   rescan via `placed.by_slot.keys()` as `refresh_remapped` does (:3950-3962);
   set the cursor to latest; `PAGE_WRITES[1]` counts evicted ranges.
   `BAKE_PAGE_WRITTEN` (:1028, :4053) may keep `mem::take` (bakes only). Tests:
   two heaps, one `page_written`, both `texture_slots_remapped` must make their
   slots due (sabotage: restore `mem::take` -> second heap fails); overflow past
   MOST then a slot in a dropped range must rescan (sabotage: remove the `None`
   branch -> slot not due). Falsifier: `({dropped} dropped)` at
   `host.rs:16778` must be >0 for row 3, and row 4 needs >1 view heap with
   `PAGE_WRITES[0] > 0`.
8. **NAN_SCRUB_STORE_INF** (mandy `b8bd37111`, fork `4c970aa`; verified,
   a-foxhound). **Premise correction:** the translator default is off
   (`lower.rs:143-148`, bitwise scrub :4297-4318), but `play.rs:119` sets
   `LVINUX_NAN_SCRUB=1` for `lvinux play` (`run` does not), so both bugs are
   reachable on the default play path. (a) Every image store is scrubbed as a
   float (:12851-12854, `textureStore.f32` :12864), so an integer/mask word whose
   bits read as NaN stores 0; ours is broader still (abs >= 0x7F800000 zeroes
   every payload and 0xFFFFFFFF). (b) `IUGE >= inf` zeroes +/-infinity at the
   colour exports (:14384/:14394) and float stores, so an overflowed 16-bit
   channel turns green/blue and the sun disc goes black. Port: `nan_scrub_bits()`
   and `nan_scrub_holds_infinity()` after :148, `HALF_MAX = 0x477F_E000`; extend
   `scrub_nan` (:4301-4306) to hold an infinity at HALF_MAX of its sign; add
   `scrub_nan_bits` (scrub only 0x7FFFFFFF, 0x7FC00000 +/- and infinities) and
   change :12853 to it; KEYED 47 -> 49 with the names after `LVINUX_NAN_SCRUB`
   (`shader_cache.rs:67`, :89). The fork's test is `emit/size_tests.rs` (+108,
   hardware and WARP; we have that file, `mod.rs:124`). Both switches default
   off, so no default changes until an A/B sets them; the one-line alternative is
   `play.rs:119` -> "0" (brings back the black blobs the scrub was added for).
   **IMPLEMENTED (a-shader-rt, 2026-12-02):** `nan_scrub_bits()`,
   `nan_scrub_holds_infinity()`, `TEST_NAN_SCRUB*` and
   `const HALF_MAX: u32 = 0x477F_E000` in `lower.rs`; `scrub_nan` holds an
   infinity at HALF_MAX of its sign; `scrub_nan_bits` scrubs only 0x7FFFFFFF,
   0x7FC00000 of either sign and the two infinities and falls back to
   `scrub_nan` when `LVINUX_NAN_SCRUB_BITS` is off; the image-store loop at
   :12851 calls it; KEYED 47 -> 49 with the names after `LVINUX_NAN_SCRUB`
   (`shader_cache.rs`); the fork test is ported to `size_tests.rs` (+108).
   Evidence: `cargo test -p lvinux-shader --lib` 346 passed / 0 failed / 2
   ignored; the two scrub tests 2 passed; holds branch sabotaged -> red at
   `tests.rs:1422`; bits switch sabotaged off -> red at `:1447`; xwin
   clippy/check for both crates green. Caveats: (a) the fork distinguishes
   `floats.contains_key` from unknown bits per channel; ours calls
   `scrub_nan_bits` for all four channels (with the off fallback) and the
   ported cases still map correctly — keep unless the fork's per-channel split
   is wanted; (b) the ported GPU test passes under Wine but vacuously (`no SM
   6.6 warp/hardware device`), so the shader builds but the bit readbacks need
   a Windows rig/WARP; (c) a stale build-script artifact had baked a foreign
   `CARGO_MANIFEST_DIR`, so `cargo clean -p lvinux-shader` was run for the
   windows target and host (4.3 + 2.6 GiB; all lanes rebuild, no source
   touched). Unverified in a run here; `is_nan_f32` exists at :4479.
Outside the four buckets, the largest measured numbers in the notes:
- **ALIAS_CAST +16.1% / ALIAS_DIRECT +15.5%** (session G, RTX 5090; fork
  `cfb8ed2`; verified plan, a-xmem). ALIAS_DIRECT exists here off
  `texture.rs:461-474` (one texture->texture copy); ALIAS_CAST removes the alias
  copy entirely: the R32_UINT/SINT host copy is created through
  `ID3D12Device10::CreateCommittedResource3` with R9G9B9E5 among its castable
  formats, and the placed R9G9B9E5 view gets an SRV on that resource. Device
  gate: Device10 + EnhancedBarriers + RelaxedFormatCasting; vkd3d-proton
  implements CR3 with a mutable-format compatibility list and reports both TRUE
  (`vkd3d/resource.c:313-370`, `device.c:9549`), so Proton is not a blocker.
  Port: fork `texture.rs:426-560` -> ours near `direct()` :468-478 (+1228 lines,
  ~700 of tests); `HostTexture.castable_r9g9b9e5` + creation branch after the
  alias_rt return, before the plain creation `resource.rs:5040` (+156); `fits`
  `descriptor/host.rs:6994` gains the castable early-true and `make_twinned`
  :7207 the cast path before `host_copy` (+374); serial invalidation in
  `HostHeap`/`make_listed`; `draw_writes_texture` guard at bind :2929, read skip
  :7868, mirror-skip :4790, table key :6113 (+279); host.rs +2 diagnostics line.
  Expected here: the ALIAS island is ~8.4 ms/frame (`texture.rs:463-465`, card
  stamp :641) against 149/208/588 ms frames = 1.4-5.6%, not the fork's 16.1%
  (different scene/machine). **Zero-code first: read the ALIAS island on the
  card-time line in the heavy scene; if ~8 ms, port default-off and A/B
  `LVINUX_ALIAS_CAST=1`; if near zero, skip.** Falsifier: ALIAS island flat,
  `supported=false`, changed light/probe values, or flat frame time. Risk: SRV
  creation is void-returning, so a bad cast descriptor is a device-removal risk;
  GPU value tests are the guard. No shader-cache KEYED change (DXIL unchanged).
- **PAIRED_FOR — restore the two dropped reflection passes (verified plan,
  a-xmem; not an eyes/strips fix).** Fork `59176ed` on main (`718d9145`, merge
  `15f27b2`); re-author from mechanism (GPL lineage, ideas only). Premise
  corrections: (i) the fork's glowing eyes/red-green glass strips were fixed by
  `LVINUX_ALIAS_TARGETS=0` alone (`NEXT-SESSIONS-AND-BATCH.md:67`), and our
  alias targets already default off (`crates/lvinux-gpu/src/alias_rt.rs:49`,
  opt-in `v=="1"`), so expect "reflections more complete", not an eyes/strips
  change; (ii) the +6.5% is one noisy RTX 5090 run at the boat (25.70 vs 24.13
  fps, `PLAYTEST:303`; part-2 base noise +1.9%, part-2 vs part-1 +6.1%,
  `:312-313`, so ~+4.6% over base2), and two enabled passes should add work —
  expect ~0 on the 5070, maybe slightly slower. Real defect: both hashes sit in
  `WIDE_SKIP_DEFAULT` (`crates/lvinux-shader/src/emit/lower/analysis.rs:329-336`),
  the wave-wide fallback is refused (`emit/mod.rs:830`), so their dispatches are
  dropped (runtime "dropped N draws or dispatches" `host.rs:16831`).
  `71883e40620a567a` = `CS_TemporalResolve2_Opaque_FrameStatistics` (30
  branches, LDS read/read2/write/write2/add/or); `34992f2b65a789a5` = the other
  reflection pass (41 branches). Each console wave64 runs as two host wave32
  lanes per thread. Phase A only (fork `59176ed`, ~1,470 core + ~650 Linux
  tests): new `emit/lower/paired.rs` (~945 ref lines: `accesses_lds`,
  `supports_paired_lds`, `paired_lds`, `swap_lanes/both/put_lanes/launched`,
  `paired_inst/mirror/paired_cross`, `paired_section_inst/paired_wave_shape`,
  f64 half-tree joins, `paired_named/parse_paired_for`). `lower.rs` hooks
  bottom-up: `:14880` strict joins, `:14543` refuse a twin branch not
  all-Uniform, `:10504` `v_writelane` `lane&63`, `:9187` refuse LanePhi
  per-lane descriptors, `:6869` group wait true, `:6393` paired LDS (title
  bounds, first-thread init), `:5661` `cs.threads`, `:5386/:5312/:5277` both
  lanes + waveAny/AllTrue, `:4768` `console_lane` `twin.is_none()`, `:4751`
  lane+32 upper, `:4694` `wave_base` xchg+first-lane+64, `:4095` ballot both
  waves into `xy.1`, `:4075` whole, `:2601-2688` run both lanes (`block_phis`),
  `:1895`/`:1575`/`:1440` fields (`half_meet = !paired`; new CS arm
  `waves=product/64`, `threads=[32*waves,1,1]`, LDS+1 for `waves>1`), `:768`
  `PAIRED`/`with_paired_lanes`, `:667` `twin/upper/lds_last/lane_scalars` +
  `LaneState`, `:36` module. `emit/mod.rs:739` `paired_form()` attempt (checks:
  no spill, threads 0<..<=1024 %64, no entry back-edge, LDS+4<=32 KiB, every
  LDS op supported, `group_sync()!=0`; `structure_wide` widening non-Uniform
  branches; `io::raise`; `resource::track`; `take_needs`/`set_needs`;
  `WAVE64-PAIRED` lines under `LVINUX_WAVE_WHY`). `bitcode.rs:95-105`
  `FpExt=8`; `shader_cache.rs:67` `LVINUX_PAIRED_FOR` 47 -> 48 (Phase A KEYED);
  `translate.rs:777` wrap the offline emit in `with_program`; tests
  `paired_lower_tests.rs` +549 Linux, `paired_tests.rs` +486 Windows
  type-check, `lds_loop_tests::tile` -> `pub(super)`. Split: B `6ad84ee`
  exactness (+~716) not needed for these two; C `8ff0d5b` per-program key (+99,
  recommended, seam `variant_key` `shader_cache.rs:396`); D `2485198`
  WAVE_BASE_FLAT (+233, independent). Tests (`TEST_PAIRED_FOR = Some(Ok)` so a
  silent skip fails): unnamed bytes identical with the switch unset; named
  fixture `wave Some(32)`; lane-varying branch both paths; ballot/reduction at
  lane 40/37; LDS bounds past-end reads 0; LDS order sync; `v_readlane 101` ->
  host lane 5; refusal `ds_add_rtn`; sabotage each once. Risk: wave-value
  combination is silent corruption; our `half_meet`/`pairs`/`uav_ord` must be
  gated (verify no `wave_size=64`). A/B: `LVINUX_WAVE_WHY=1` must print
  `WAVE64-PAIRED ... wave Some(32)` for both hashes, nothing refused; switch
  off byte-identical (two base runs, fork noise 1.9%); switch on changes only
  those two DXILs and only reflection content; fps ~flat. Port A (+C),
  named-only, translator default off, `play.rs` after the picture A/B.
  `LVINUX_HEAP=mi` (+4.9%) is within noise; the Hydra detail settings are a
  play choice (draws -34%, preparing 37-44 -> 19-25 ms, with pop-in). Nothing
  new for d9978 or the relay fetch: the notes contain no d9978 run; R6 group
  pack remains the only d9978 lever in the roadmap.

## Heavy-frame backlog (instrumentation first, then decide)
1. Direct-dispatch launch size: `LVINUX_GPU_TIMING`/`LVINUX_GPU_TIMES` diagnostics
   build, `draw.rs:5098` dispatch XxYxZ, `op_text` draw.rs:5542-5547. Known from the
   2026-12-01 dumps (a-shader-rt): group 8x8x1 / 64 threads; a full 2560x1440 launch
   would be 57,600 groups, while indirect records peak at 465/663; native loop bounds
   17 and eq-2, the emitted 4096 `LOOP_LIMIT` is never reached; one barrier
   (`s_barrier` — the "2 barriers" count was call+declare). The 0.08 ms / 449 ms
   anomaly is resolved: different run, menu pipeline; d9978's row is 445.17 ms per
   binding. Residual question: dispatch vs post-dispatch wait inside that binding
   window. IMPLEMENTED, verified, uncommitted (a-sync, 2026-12-02):
   `DISPATCH_END = 14` after `FULL_WAIT` (:38), `KINDS` 15, NAMES tail "end of a
   dispatch" (:43), test assert `DISPATCH_END == KINDS-1` (:272); the stamp is
   inserted at `draw.rs:5130` immediately after the
   `unsafe { list.list.Dispatch(x, y, z) }` at :5129. Release-safe
   (`card_stamp_for` `host.rs:12215-12222` has no `#[cfg]`). Evidence:
   `cargo xwin check --locked -p lvinux-gpu --all-targets
   --target x86_64-pc-windows-msvc` EXIT=0 (log
   `/home/sanjxz/vic-static/cardtime-xwin-check.log`); the `#[test]` is only
   type-checked on this host, no run claimed. Every other `.Dispatch(` site
   (52 hits, 21 files) classified: title direct = draw.rs:5129 (now stamped;
   DISPATCH at :5096); title indirect goes through ExecuteIndirect and is
   already stamped INDIRECT_DISPATCH/INDIRECT_DRAW :7207; our clamps, card
   steps, internal passes, replay and tests are deliberately unstamped
   (list-level stamps CLAMPS :6926, CARD_STEPS :1826). Missing the draw.rs
   insert would leave an unused const — clippy `-D warnings` catches it, the
   card_time test does not. One run with `LVINUX_CARD_TIME=1
   LVINUX_CARD_TIME_EVERY=1`, then read `card time of a timed frame by kind`:
   `dispatches X ms (N1)` vs `end of a dispatch Y ms (N2)`. Rule: the d9978
   by-pipeline value Z ~445 ms with global Y ~0 and N1 == N2 -> the dispatch owns
   the row, H4 dies, target H1/H2/H3; large Y -> a post-dispatch wait or
   un-stamped segment work; Z << 445 -> the bind row was inflated elsewhere.
   Caveats: the by-pipeline map is keyed by pipeline alone
   (`card_time.rs:79,171-173`), so the d9978 row is labelled "dispatches", its ms
   is X+Y and its count is twice the dispatch count — the split exists only on
   the global by-kind line. Both stamps share `MOST = 4096` slots (one reserved
   for the close stamp): 2,047 dispatches keep both, the 2,048th's end stamp is
   refused and the tail is charged to the last kind — N2 < N1 means truncation,
   distrust the tail (d9978's list is one dispatch, so it should not bind).
   Cost: one extra EndQuery per dispatch on timed frames only. Launch dims need
   the diag build: `--profile diag --features diagnostics`
   + `LVINUX_GPU_TIMING=1`, grep `slow list command.*dispatch` for
   `dispatch {x}x{y}x{z}` (~10x frame cost, dims unaffected).
2. Indirect groups: clamp-shader UAV dump (`indirect.rs:81-225`); `ran_indirect`
   `draw.rs:7252` identifies the kind; mesh aggregate cannot test d9978. The kind-2
   dispatch count beside the group counts landed 2026-12-07 (E1; `indirect.rs:57-86`,
   printed in the `indirect mesh dispatches:` line, `host.rs:17667`): at the flip a flat
   count with the ~25× group jump means the same dispatch was enlarged, both jumping
   means more dispatches as well, flat in both sends the question to E2. Its focused
   test run is deferred to the next device window (no native build; Wine forbidden while
   the card is held).
3. Per-lane depth: `LVINUX_SHADER_LOOP_LIMIT=64` (`emit/mod.rs:163-171`).
4. Tooling: xmem PR #134 `LVINUX_LIVE` (per-pass skip/census + A/B turns) is a
   measuring aid toward attributing the 445 ms dispatch; ours has `LVINUX_AB` but no
   skip-by-name.
5. ec982a `CS_DepthCopy` is 11.2 ms typical but has no census/DXIL dump in
   `/home/sanjxz/vic-static`; measure before drawing conclusions.
6. d9978 gather reorder (H2; plan verified, a-shader-rt). A post-lowering bitcode
   pass (`emit/bitcode/opt.rs`, pass bits + `optimise` :458, run from
   `emit/shader.rs:832`) moves the trio's contiguous read-only run (handle chain +
   three `textureGather` + extractvalues, dump `%2596..%2620`) to just after the
   quartet's extractvalues at dump :2825, so the driver can issue four gathers and
   use a partial wait instead of issuing the trio behind a full `vmcnt(0)`. Rule:
   move only `Attr::ReadOnly`/`Effect::Pure` instructions; stop at any write,
   store, atomic or `dx.op.barrier`; every operand must dominate the new site
   (`%7` at dump:80, `%2420`/`%2413`, `%2430` do); DXIL SSA has no
   destination-old-value reads. EXEC: the trio follows the 0x1284 restore, so its
   guard equals the quartet's; never move the `s[24:31]` triples across
   `s_cbranch_execz` 0x14dc. Do not reorder the native ISA (a full wait after the
   trio would cover all four and delay the first consumer). Offline validation:
   `lvinux translate` on
   `/home/sanjxz/vic-static/census-containers/d9978c76c746d809.dxbc` against the
   baseline `__d9978c76c746d809_..._Cs.dxil` (92,084 B): 40 `textureGather` /
   34 `sampleLevel` / 16 `textureLoad`, identical operands and uses; only call
   positions move. Test: a synthetic `NativeProgram` in the `emit/mod.rs:2694-2703`
   style asserting trio-before-consumer order and operand identity; sabotage
   disables the pass -> red. Bound: 150 waves (115,200 wave32 warps, 16 warps/SM
   at 115 VGPRs); static exposure 0.24 ms at G=10/L=400 (0.14 ms for the six
   quartets actually present), so 445 ms would need ~744k cycles/group — the loop
   trip count or throughput must explain it. Falsifier: reordered card time
   unchanged or worse, or any picture difference -> H2 dead. Gate H2 on the
   DISPATCH_END split in item 1: it only matters if the dispatch owns the row.
Either outcome is still the title's work; R0a and the R1 translator forms are the
near-term levers aimed at the same asset family.

## Open-PR sweep notes (2026-12-02)
- foxhound: 72 open PRs, `gh` access fine. Applied 381, 287, 404, 291, 276+327, 397,
  387. Not applicable: 402/398 (ports of ours), 411/409/388 (our DXC fallback
  `hlsl.rs:60-83`), 399/337 (already ours), 383 present-aside (FG only; part 1 already
  ours `streamline.rs:2147-2176`).
- LVInux-xmem: 41 open PRs. Applied #133 (R0b), #110 (R4). #3/#1 stability only; #109
  already fixed; #44 skip (R7); #136 RADV-only (`LVINUX_PAGES`); #134 `LVINUX_LIVE`
  is a measurement tool.
- ReVIctory: 5 open PRs. #3 is **not applied here** (no `LVINUX_SECTION_MB`;
  the earlier "Applied #3" was wrong) — it is the port-now item, plan above;
  #7 is panel observability only; #4 (640x480), #5 (Series S host FidelityFX;
  ours as `LVINUX_PC_FSR`, FSR3-FG gap), #6 (docs) — none speed up our 1440p
  DLSS path.
- Leila: 1 open PR (#5, launcher install dir, +1/-1) — nothing.
- foxhound #379 unwatched differential uploads: not in this shot (82,204 ranges /
  34.2 MB, avg 416 B — a 16 MiB whole-copy range cannot fit); check other scenes.
  #357/#372/#395 are portable host-side wins but matter only when the card idles
  behind the submitting thread — ours does not.
- xmem #126 PAGES_CPU_QUIET: reads from the card 550 MiB/4.8 min -> 18 MiB, copy
  10.9 -> 2.1 ms — corroborates the fetch target but is their page-residency model
  (`um/residency.rs`), absent here.
- SandBar-developer/LVInux-SandBar: 0 open PRs.
- Our upstream could not be checked: `GraphQL: Could not resolve to a Repository with
  the name 'trustno1-coder/VIctory-NVIDIA'` (DMCA-blocked, HTTP 451 since
  2026-12-01T18:46:46Z). Fork PRs claiming to port our #1938/#1939 could not be
  cross-checked directly.

## Not worth doing (measured or contradicted)
- SandBar RT / present smoothing / relay-ahead / SUBMIT_FRAMES when card-bound (their
  docs: fps unchanged within noise; mandy: no gain when the card is the wall).
- Memory pressure as the 445 ms cause (our VRAM correlation refuted).
- Control-flow/bounds/texture translation inflation (offline DXIL 1:1 vs native ISA);
  the separate exact-float-emulation term is R1a's open question.
- Global `DONE` broadcast, guard_ahead, worker-count caching: cheap cleanups only.
- ReVIctory cold GetWriteWatch skip: their 11.2 GB/12 ms -> 5.1-5.7 ms measured in RT
  steady state on AMD; with hardware RT our arena traffic should be far lower —
  measure at `timeline/hooks.rs:185` before porting.
- Leila #4 working-set trim (`LVINUX_TRIM_BELOW_MB`): 6 GB more free RAM, fps
  unchanged 27.4-27.6; paging remedy only.
- a-sync's dead list: rehash runs (`host.rs:4511`; `card_batch:4463` already joins per
  copy, <1 ms); land_capture (removes the fetch round-trip, not the bytes; neutral
  under the bandwidth hypothesis); any submission-lock/relay_wait/land/recycle change
  (measured neutral).
- mandy addendum ruled out: #2688 double-buffered barrier halving (d9978's DXIL has
  2 barriers total, `emit-d9978/dump-d9978c76c746d809.txt` — no effect); #3016 dynamic
  slots (try 524,288 only if the "exhausted-table" counter `draw.rs:1654-1657` is
  non-zero; run M had none); #2952/2981/2091/3002 already local or not applicable;
  #2800/#2822 wall-time/startup only.
- xmem checked-not-missing: #43 `USER_MEMORY_CARD` absent from our translator
  (`memory_ready` gated on `SLOT_MEMORY`, `draw.rs:2970`); #13 early depth already
  (`emit/mod.rs:219,243,1957`); #67 placed-before-copy twins already (`list.rs:1873`);
  #31 no gain (22.6 -> 20.8 fps); #114 shutdown only; #26 audit/input; #68 FSR FG
  already ours; #47 per-level GPU-written bookkeeping is correctness, not fps; #106
  learned read-ahead only helps cold streaming on slow disks (NVMe resident scene: no
  effect). xmem's `um/`, `pull.rs`, `gpuvm.rs`, `material_demand.rs`, `memory/card.rs`
  are Linux/RADV-only; `jobs.rs` has no gap; `pipeline/variants.rs` only first-use
  hitches.
- vkd3d layer as the 15-17%: closed. Our own A/B (`VKD3D_CONFIG=no_descriptor_heap`,
  `docs/linux-proton.md:298-303`) fixed the Xid 31 fault 4/4 with no measurable frame
  loss, and our shaders are the exact SM 6.6 bindless pattern that path serves;
  VKtory's controlled fork agrees copies/copy-back dominate. Do not spend a rig run
  on the descriptor-heap direction.
- Wholesale Vulkan backend port (VKtory/alseif0x): ~50k of lvinux-gpu's 94k lines
  are D3D12-coupled; the reusable core is `draw.rs` State + mapping (~4-5k lines),
  S2 port + S4 rewrite is 5-8k new lines; the fork's NVIDIA support is unfinished
  (issues #168/#159/#161/#179/#158), and a wholesale backend gives up Windows-native
  D3D12/Streamline/DLSS/FG in the same binary. Their own fork experiment also shows
  removing copies alone did not raise fps.
- AMD `IAmdExtD3DShaderIntrinsics_IntersectBvhNode` (vesper's RT path): vendor
  extension with no NVIDIA equivalent, and their NVIDIA fallback (software node
  tests) is behind our 14/14 full-loop DXR RayQuery lift. Running the title's 52
  BVH-builder programs is equally moot — we build host BLAS/TLAS and already match
  their 1536 MiB BVH cap (`hwrt.rs:833-867`).
- a-shader-rt's exclusions: `LVINUX_INDIRECT_MERGE` merges nothing (5,109
  executions a frame typical, 7,636 heavy; "0 could join"; ~60% arrive "after the
  title changed their binding"); wave64 folding is dead (wave64 = 0 in all four
  heavy programs; `docs/wave64-folded.md` 18.0 vs 18.3 ms); pipeline creation and
  compile are clean in steady state (translations 0-9 ms, all cache hits, masked
  twins lazy — the 36.6 s world-entry frame is the title's own load).

## Licensing
Our tree is GPL-3.0 (`LICENSE`). `foxhound` GPL-3.0-or-later, `revictory` and `leila`
GPL-3.0-or-later/GPLv3, `mandy` GPLv3, `LVInux-SandBar` GPLv3. Ideas may be
reimplemented; keep per-feature attribution comments and never copy code without
them. **Title patch bytes (R0a) are game data — never commit; verify by length +
BLAKE3 in the loader pattern.**

## Watchlist new-fork wave (2026-12-02, in progress)
PortWatch race ranks: LVInux-xmem 78.5%, ReVIctory 70.8%, mandy 69.5%, Leila
68.8%, eikkapine/lvinux-amd 65.8%, foxhound 61%, Whiplash-NVIDIA 60.9%, vesper
59.8% (RT on), NVIctory 41.4% (RT on). A Dec 1 DMCA wave removed VIctory-NVIDIA
(ours; 60.6% last score, 782 testers) and many forks (~7,900 repos). Assigned:
- eikkapine/lvinux-amd (race #5) — a-xmem: **done**. Single squashed commit
  ("jaxe: Xbox Series compatibility layer", 2026-12-01, `a60ac13`, no history);
  same LVInux lineage with `jaxe-*` crates, GPL-3.0-or-later; the "amd" name is
  misleading (D3D12 on Windows, Proton on Linux). Barrier joining is the same
  xmem item already in R5; new here only texture level store (R4, pop-in) and the
  relay fetch guard (R2b item 2, stability). Part 2: static-sampler order,
  water-tile wave32 fix, descriptor-store marking, heaps-at-submit, WC no-back,
  in-place memory, Wine section handling, DSP and Agility staging are already
  ours; its RT builder input readiness is covered by our BLAS shadow refresh
  (`hwrt.rs:3493,:3552,:3670,:3757`).
- monte-alt/vesper (race #8, RT on) — a-mandy: **done**. GPL-3.0, our architecture
  renamed. RT via the title's own 52 BVH-builder programs plus AMD's
  `IAmdExtD3DShaderIntrinsics_IntersectBvhNode` node test (`shader.rs:90-103`);
  NVIDIA fallback is software node tests (`host.rs:1295-1305`) — behind our
  14/14 full-loop DXR RayQuery lift, no port. Builder costs them ~40 ms card time;
  RT-on 19.03 fps on RX 9070 XT. Transferable only: JOIN_PARTS=16 (R5), SEND_OWN
  pre-warmed slab (R5), CleanCache (low: ~0.7 ms/frame here). Their
  `VESPER_BVH_MAX_MB=1536` equals our BLAS cap (`hwrt.rs:833-867`).
- n-romanovich/NVIctory (race #9, RT on) — a-foxhound: **done**. GPL-3.0-or-later,
  HEAD `5a4f6d30`; NVIDIA-only fork with software RT only (no DXR/RayQuery/TraceRay
  anywhere — its "RT" is the title's Wave32 compute). CPU/host-bound, not card-bound
  (4x pixels for +7% time); most of its NVIDIA work is already ours. New here:
  fault drain + prefetch, BCPack cap (R10). Reject its `LVINUX_FRAME_CLOCK`
  (dilates title time). Its 2.3 fps table entry is our build `df2daaf`, scene/settings
  differ — not comparable.
- Whiplash-NVIDIA/AMD — a-mem: **done, RT-off**. The canonical account is gone; five
  third-party mirrors are live (vishhhh999, ldx-007 `c6387c8`, MogroWang, ItsYusei99
  `fc05f1c`, FullMetalMaster). No `hwrt` module; its docs call native DXR "not
  practical"; play defaults to the ambient stand-in (`LVINUX_AMBIENT=0.8`). The
  60.9% race figure is not RT-on; only profile deltas transfer (R12).
- Leslie-d-a/VIctory-NVIDIA-HWRT — a-mem: 451 DMCA, but the content survives in our
  own port (`hwrt.rs:15-18`, credits `61e389e0`+`5f55bca8`, original dakisback2) and
  the author's reachable `dakisback2/LVInux-Nvidia-Linux` (GPL-3.0, pushed
  2026-12-02: hwrt 3,467 lines, rayquery 8,698 lines, RTX 5080 + Proton-GE,
  `LVINUX_HW_RT=1` default). Nothing to recover; only newer fixes to diff.
- kc01-8/LVInuxNVIDIALINUX — a-mem: 451; survivors `lvinux-linux/lvinux-nvidia`
  (RTX 5070 Ti/Proton-CachyOS, merged 53/67 of CreepyTobi's fork) and
  BoyfriendOfMandy (above).
- Slaktarn700/SlaktarnVI — a-mem: reachable, Linux+AMD only; RT works but slow with
  picture problems. Its Proton patches and `LVINUX_BATCH_BUFFERS` are the
  transferable parts (R12).
- vktory6/VKtory (Vulkan backend, Linux/RADV) — a-sync: **done, watch only**.
  GPL-3.0-or-later, HEAD `d59b4f8a`, "not ready to play"; replaces the D3D12 host
  with greenfield/vkback (34.5k lines) + umem, title memory as dma-buf BOs at fixed
  CPU addresses, DXIL via dxil-spirv. 17-23 fps on an RX 9070 XT (RADV) — different
  scenes, not comparable to our 150/206/594 ms. Its controlled vkd3d-proton fork
  (`lvinux/inplace`) placed 4,151 buffers/903 MB with 0 failures and a correct
  picture, yet fps fell 15 -> 7.5 (inconclusive: 3-5 GB MemAvailable, 2,470 ranges
  not umem) — the only controlled split of a D3D12-on-vkd3d frame, and it says the
  layer is not the 80-85%: copies/copy-back are. Also found alseif0x/lvinux-vulkan
  (pure-Rust Vulkan backend): calls winevulkan from the PE and imports host RAM with
  `VK_EXT_external_memory_host` — 16 MiB in 2.67 ms, 2,097,152/2,097,152 dwords
  verified in 4.68-6.20 ms, zero vkd3d-proton, 12 extensions under Proton — but it
  covers host-importable memory only (no dma-buf, no VRAM placement), so it cannot
  carry the title's GPU memory model. No Proton switch bypasses vkd3d for a D3D12
  title.
- **codeberg.org/TrustNo1-Coder/Darner — the live upstream** (renamed VIctory-NVIDIA:
  `darner.exe`, `DARNER_*`, crates `darner-*`), GPL-3.0, HEAD `a7d321b` 2026-12-01,
  history squashed at `02c89696`. Delta vs our perf/parity `6ae4b202`: 522 files,
  +82,135/-14,155 (mostly the rename). Post-snapshot delta `02c89696..a7d321b` (19
  commits, a-mandy): **no commit lowers the 445 ms dispatch**, and the park work is
  present in effect here. Present: `0537154` texture park counted no room for card
  copies (`pool.rs:1114-1141` subtracts `shadow::card_room_kept`; at the 80% line
  with FG, 798 MB of copies' second side fell into PC memory, card 38 -> 113 ms,
  14.8 -> 6.7 fps — our tree has `card_room_kept` `shadow.rs:483-498` but no park);
  `463abe4` park percent — ours already sets `LVINUX_TEXTURE_ROOM_PERCENT` 80/86 +
  `LVINUX_FRAMEGEN_ROOM_RESERVE=1` (`play.rs:534-535`, read
  `resource.rs:3027/3064`), only the park parameter is absent; `a7d321b` FG-copy
  half — our copies already run to 97 hundredths and keep their room
  (`shadow.rs:648/682`). Absent, ranked: preload UI (`a7d321b`,
  `apps/darner/src/preload_ui.rs:1-526`) makes every pipeline the title created, not
  only those drawn — useful for reproducing the d9978 set; card ledger `e2675de`
  (diagnostics; our `card_time.rs`/cardmeter already attribute); `f08e807` root-arg
  skip (CPU-side, unmeasured — skip); `82aa862` NIS sharpen (off; adds a full-screen
  pass after DLSS — do not port for R1a). Correctness: `d35ddd0` stand-in view
  device-loss (~493 lines, `noneutral.rs`) — do not port blind; `853cf3c`
  `LVINUX_KEEP_BUFFERS` (18 lines, fixes missing plants/shadows for one picture);
  `c0bb8fb`/`cde612e` history only. Open PRs, all need code before an A/B: #54 DLSS
  FG present on the sender thread (mean frame 38.7->38.2, 40.0->37.2, 39.9->38.4 ms;
  frames >=10 ms 41->27%, 31->15%, 43->28%; flicker 116->65 per 1000); #58 FSR3 FG
  rect read-back sized from motion vectors only (first FG frame failed E_INVALIDARG:
  buffer 2,073,600 vs 4,285,440 B — correctness); #61 inplace/xmem `SEC_COMMIT`
  (`DARNER_XMEM_SEC_COMMIT` off, memory placement).
- **gitlab.com/BoyfriendOfMandy/lvinux-linux-nvidia** — working R1a `host_float`
  port (see R1a) and the pipeline-library fix (R4); its notes carry a 45-fork sweep
  (fixed-trip pixel loops for reflections, cube arrays, release build 17.0 vs 23.5
  fps under Wine) and the 11 DMCA-deleted repos.
- **gitlab FermataRest/NVIctory** — same hash as the GitHub clone; the BVH
  straight-line lead (R4) is its only new item.
- **gitlab kozmic-group/lvinux-nvidia-turing** — 8 GB Turing VRAM/submission
  maintenance (`maintain_pools`, `trim_spare_chunks`, `texture_occupancy`,
  `eviction_rank`, `texture_placement`, `local_over_budget`; commits `1c0d130`,
  `37e8c74`); 20.4/24.8 rendered fps, CPU refreshes 22-32 -> 8-13 ms/frame;
  indirect for our card-bound pass.
- **github DesignWithTommy/i95-GTA6-PC-Launcher** — archive, not a fork; `vendor/`
  keeps source for `vendor/nvidia` and `klbf`; a recovery source for DMCA'd repos,
  no delta.
- Checked, no lead: lawietryu4/lvinux-8gb-prs, Ahmet-Dedeler/LVInux-7900XTX,
  SantaFromFinland/lvinux-amd-gift, Rtmaz/victory-fork,
  worldwideraidersroblox/LVInux, Xbygone; GitLab search covered all
  victory/nvictory names. GitHub upstream returns DMCA 403; Codeberg's search
  endpoint refuses under load (direct API and clone worked).
- **Watchlist refresh (a-revictory, 2026-12-02, read-only):** PortWatch live
  over IPv4 (large JSON still truncates); partial leaderboard 2026-12-02T02:28Z:
  LVInux-xmem 79.3 (20.6 fps) > Eikkapine 66 > foxhound 61 > SlaktarnVI 58.5 >
  Whiplash-AMD 42.1 > NVIctory 41.4 (2.3). Five candidates ranked; one port-now:
  (1) **SandBar-developer/LVInux-SandBar `aebf9cec` — PORT NOW:** stop leaving
  out the decal-heap defrag (`02384a60fda6f2d0`) and heat haze
  (`731a39171b568298`) by default, delete `PLAY_FACES_FIX.cmd`, rename the F1
  row, and keep only haze out under ULTRA PERFORMANCE; run the reflections'
  transparent-layer miss program and leave out only the opaque one (`52403f58`,
  fixes glass reflections, RTX 5060 Ti 2026-12-01); sampled-slot marks off by
  default (`533eecfa`, 62.8 -> 52.1 ms card frame on RTX 3090, native 1440p).
  Ours missing exactly: `play.rs:132` (`LVINUX_LEAVE_OUT=02384a60fda6f2d0,731a39171b568298`),
  `play.rs:138` (`LVINUX_SAMPLED_MARKS=1`), `menu.rs:281` default LEFT OUT,
  `draw.rs:5173` skips `MISS_OPAQUE | MISS_ALPHA` (and the `:6978` message), and
  the `pipeline/make.rs:224` doc quoting the old 11.85 ms. The heavy fixes are
  already at HEAD (`emit/lower/pair.rs`, `lower.rs:812 with_pair_meetings`,
  `wave64_tests.rs:961`, `emit/mod.rs:205-225`); defrag was 11.85 ms of the card
  a frame (2026-11-26) -> ~26 us a dispatch; same frame times once made, no
  crashes (RTX 3080, Series S, DLSS Quality, 2026-12-02).
  (2) **Wallsy19/scorpion-emu `f8f4dd1c` — small FSR3-only port:**
  `LVINUX_FG_PREPARE_GRACE` (default 2, max 2; upstream PR #3863) keeps FSR3
  generation on through two presents without a prepare dispatch; ours has no
  `missed`/`prepare_grace` in `streamline/fsr.rs` (`before_present` :739).
  Measured 6.3 -> 7.9 real fps and 7 -> 0 stalls (RTX 2060 6 GB, build-level).
  (3) dakisback2 `c399f295` — already ours (bvh64/bvh32 lift, BLAS refits,
  concurrent batches, NVIDIA wide indirect; only `LVINUX_HW_RT` default
  differs); optional A/B with `LVINUX_HW_RT=1 LVINUX_HW_RT_WHY=1`.
  (4) n-romanovich/NVIctory `5a4f6d30` — optional/large software RTGI; only
  `b1c8ac26`'s 38-line fault-drain/eviction (128 -> 2048 faults/frame, 128 KiB
  prefetch) is surgical. (5) alimuzhiru/momsbisburi `7b1c3a19` — already ours;
  its `LVINUX_VRAM_ADAPT` needs a `vram.rs` module we lack. Checked, no top-5:
  Aspect12 (switches n.s.), lobomfz/xmem (`LVINUX_QUAD_GUARD`, shader
  correctness), luannzin (PR #11 HUD-less already ours), Piggywu981,
  readmet3xt-lab; Codeberg Darner `a7d321b` and GitLab mirrors unchanged.
Port status, 2026-12-02: **SandBar `aebf9cec` + `52403f58` + the play half of
`533eecfa` are in the working tree** (play.rs:130 no `LVINUX_LEAVE_OUT`
default, :149 `LVINUX_SAMPLED_MARKS=0`; draw.rs:5170 leaves out only
`MISS_OPAQUE`; menu.rs:281 RUN / HEAT HAZE LEFT OUT / BOTH LEFT OUT; launchers
and docs/linux-proton.md updated; PLAY_FACES_FIX.cmd kept as an alias). Verified
off-tree: `cargo xwin check --locked -p lvinux-gpu -p lvinux --all-targets`
exit 0, same clippy with `-D warnings` exit 0, and the Windows test binaries run
under Wine - the new assertions pass and sabotaging the old defaults fails them.
Fork measurements: defrag 11.85 ms -> ~26 us a dispatch; sampled marks 62.8 ->
52.1 ms card frame (RTX 3090, native 2560x1440). **Wallsy19 `f8f4dd1c` (FSR3
prepare grace) is also in the tree** (`streamline/fsr.rs`, `LVINUX_FG_PREPARE_GRACE`
default 2, unit tests). None of it has been exercised by a live run: the runner
is the `72f31f2f` build with the old defaults, so a rebuild comes first.

No finding enters the plan until it has repo file:line and a measured effect.

## Feature-completeness matrix for the gate "game + full RT + all effects + DLSS/MFG/Reflex"

(a-foxhound, 2026-12-02, read-only; status: wired+default / wired opt-in /
unverified / broken / absent). The full table with all anchors is in this
section's source report; distilled:

| Feature | Here | Where | `play` sets it? | Blocker / open item | Mark |
|---|---|---|---|---|---|
| DLSS SR | `LVINUX_DLSS=1`, quality preset; raw default off | `streamline.rs:418-465`, `play.rs:516-522` | **yes, default on** (`play.rs:247-250`) | needs fetched Streamline files | wired+default (1.17 upscalings/frame 2026-12-01) |
| DLSS-G 2X | `LVINUX_FRAMEGEN=1` + `_X=2`; raw off | `streamline.rs:1255-1280`, amount `:2740-2782` | only `--framegen n` (2..=6, `play.rs:251-254`) | off by design (`b4e1b08`, 14 vs 20 fps); RTX 40+/HAGS; snapshot leak was opt-in | wired opt-in (2X f18, 4X p23 measured) |
| MFG 3X-6X | `LVINUX_FRAMEGEN_X=3..6`; `LVINUX_MFG_UNLOCKER` RTX 20/30; `LVINUX_FORCE_MFG_RTX40` | `menu.rs:239/:246-247`, clamp `streamline.rs:2762-2781` | only when asked | driver max clamp; 3X on RTX 40 needs the mod; 4X steady state logs `setDynamicMFGParams` status 1 every present + one `setReflexSyncFG` -3 on the 5070 (`hdr.md:205-208`) — noise, fixed multiplier works | wired opt-in (4X measured on the gate rig) |
| Reflex | no switch; `slReflexSleep` absent | fetched only in `if plan.framegen` `:1255-1259`; on `:1267-1273`, toggled `:2754-2757` | follows FG automatically | FG-only by design (`docs/dlss.md:150-154`); standalone missing; FG-off 25.0 vs 26.8 fps | wired, FG-coupled only (`on=true code=0`) |
| RT reflections | `LVINUX_BVH_BUILDER=1` or `LVINUX_HW_RT=1`, **off by default** | `hwrt.rs:47-79`, `pipeline.rs:392-396`, `draw.rs:5161-5167` | no (only `--set`/`-More`/F1); sets `LVINUX_BVH_MISS=1` `play.rs:116` | two reflection passes dropped via `WIDE_SKIP_DEFAULT` (PAIRED_FOR); `52403f5` alphamiss fix pending; keep BLAS budget 7000 | wired opt-in (4763 BLAS / 615 MB measured) |
| RTGI / ambient | same RT switch; `LVINUX_AMBIENT=0.8` is a stand-in, not RTGI | `ambient.rs`, `play.rs:110` | no | none named; RT is not the bottleneck | wired opt-in, measured (14/14 ray-query programs lifted) |
| RT shadows | same RT switch | `hwrt.rs:47-79`; `CS_RaytraceShadows_Mixed` 0873f80dd84a3c5c, `CS_ShadowTileBalanceRTCost` 7b2c3c1db2298f44, `CS_GenerateShadowMasks_Checkerboard_NoHair` 5cf00dc39042edaf bound frame 33534-33535 | no | `rtDynamicShadows=true` in settings.xml; our DXR 1.1 manager runs the queries | **wired opt-in, present in the title's frame (run 3)** |
| SSR | no layer switch | title's `CS_ResolveScreenSpace` `ambient.rs:56-64`; `CS_RayPrePass_Opaque_SSR` 7168dd781ca7efb9 + `CS_ScreenSpaceBentConesCheckerboard` 117143a278e9a631 + `CS_CacheScreenSpaceRadiance` e6d8226a6870f577 bound frame 33534 | n/a | `waterReflectionSSR=true`; SSR prepass/resolve and the BVH ray path (`CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed` f22a76fcb967ee59, 156 timed frames) are separate live passes | **wired (title-side), present (hybrid)** |
| Motion blur | title effect, translated | `CS_MotionBlurDownSampleWithVBD` 51e19585b4753814, `PS_MotionBlurProcessNeighborhood` e2074561159aaa87, `PS_MotionBlurLowRes` c19a0b6c544d5e78 bound frame 33534 | n/a | `motionBlur=true`, limit 16; our translated pipelines execute it | **present (run 3)** |
| DoF | title effect, translated | `CS_DOF2TileClassificationDownsample8x8` 291822a279c07067, `CS_SceneColorTemporalResolveDualOutputDOFAware` c89f7bd38af4f529 bound frame 33534 | n/a | renderer-driven (no settings tag); our pipelines | **present (run 3)** |
| Bloom / exposure | title effect, translated | bloom Karis downsamples 93cbd0fbe56c13e3/84cab312955c0693/78f54f95839e3adf, `PS_UpSampleBloomFilterBlend` 5460ce5f3b925eee (7 calls a timed frame), `PS_CalculateExposure` 00fae01469d3945d, `PS_ResetExposure` 42ac930cbc57650f, all frame 33534-33539 | n/a | no settings tag; our pipelines | **present (run 3)** |
| FSR3 FG | `LVINUX_FSR_FRAMEGEN=1`, raw off, 2X only | `fsr.rs:507-527`, `play.rs:538-557` | yes on `--framegen` with `--fg-type auto/fsr` | needs DLSS upscaling + FFX DLLs; not exercised by the 12-01 gate runs | wired opt-in, unverified on the gate rig |
| FSR4 | `--fg-type fsr4` -> `LVINUX_PC_FSR=1` + `_FSR_FRAMEGEN=4` | `play.rs:496/:512-514/:546-547`, `fsr.rs:528-543` | only with `--fg-type fsr4` | experimental, AMD PC path (RDNA 4), SDR only, 2X max | wired opt-in (experimental) |

Framing notes: "all effects" is operator-defined — the tree's only definitions
are `hdr.md:174-175` and Bink playback (`hdr.md:901-909`), no itemized list.
The five effect rows were unverified until 2026-12-02, when run 3's log closed
all of them as present: the proof is `first bind ... frame=N` (every
translation happens during load/prefetch, so translation alone proves
nothing), the container names recovered from known-shaders.bin (19,108
records, hash = first 8 bytes of blake3), count recurrence from the `card
time` lines, and the title's own settings from
`.../data/7952987A/storage/settings/settings.xml` (graphicsQualityPreset 0,
custom). SSR caveat: binding proves the prepass/resolve are used at frames
33534/33691, not that every reflection is traced into the BVH - the SSR
passes are cheap and never surface in the top-16 card-time lists, while the
BVH/raymarch passes do recur (156 timed frames). `play` strips inherited
`LVINUX_*` and writes its own map (`play.rs:1369-1377`), so RT/MFG mods arrive
via `--set`, `-More` or the saved F1 menu, never the shell environment.
Cross-check with the a-mandy default-path verdict: no contradiction, except the
4X `setDynamicMFGParams`/`setReflexSyncFG` steady-state log anomaly is real on
the gate rig (functionality unaffected). Stale anchor: R0c cites
`crates/lvinux-loader/src/title_quality.rs:50`, which does not exist here —
re-anchor before routing "all effects" through title quality. R1a holds:
`LVINUX_HOST_RDNA` is honored only by `translate`, not `warm`/`precompile`.

## Run-wave readiness (a-sync audit, 2026-12-02 05:52 UTC, HEAD `72f31f2f`)

The run-wave sequence as the tree actually is, not as the lane list said. While this audit
ran, the lead committed `72f31f2f` ("checkpoint: card time, runner log, shader and
DirectStorage fixes", 43 files, +6,836/-340); most lanes below are now in that commit, and
the working tree is five files. Source anchors are as of this tree; roadmap line numbers
drift with every fold.

### 1. Tree state, by lane

`git status --short` at 05:52 UTC (everything else is in `72f31f2f`):

| file | change | what it is |
|---|---|---|
| `AGENTS.md` | +9 | the checkout's Working Rules |
| `crates/lvinux-gpu/src/host.rs` | +23/- | FG snapshot counter moved here from `streamline.rs` (fix already in the checkpoint; this is the follow-up move) |
| `crates/lvinux-gpu/src/streamline.rs` | +33/- | the same move; `fg_snapshot_kept`/`fg_snapshots_released` deleted, readers use `host::FG_SNAPSHOTS_HELD` |
| `crates/lvinux-shader/src/emit/mod.rs` | stat-only | `git diff` is empty; no content change |
| `docs/roadmap.md` | +72/- | this ledger |

Lane status (committed unless the row says otherwise):

- **card_time / DISPATCH_END — COMPLETE, verified.** `card_time.rs:39` `DISPATCH_END = 14`,
  `:43` NAMES tail, `:272` test; `draw.rs:5096` DISPATCH before and `:5130` DISPATCH_END
  after the `Dispatch` at `:5129`; list-level stamps in `list.rs`, `texture.rs`,
  `host/card_steps.rs`; `host.rs:12251` `card_stamp_for` (release-safe). Evidence:
  `cargo xwin check -p lvinux-gpu --all-targets` EXIT=0 (`/home/sanjxz/vic-static/cardtime-xwin-check.log`);
  the const test is type-checked only on this host.
- **log_runner — COMPLETE, verified.** `lvinux-loader/src/lib.rs:86` the 12-name allowlist,
  `:107` `log_runner()` (info, target `lvinux`), `:117` `$WINEPREFIX` then
  `$STEAM_COMPAT_DATA_PATH`, `:128` the pure line; called at `run.rs:361`. Host tests: 4 new
  pass, dropping `GAMEID` turned 2 red (`log_runner-host-test.log`, `log_runner-sabotage.log`,
  `log_runner-host-rerun.log`).
- **hwrt rows 4-5 (R15) — COMPLETE, uncommitted check is live.** `hwrt.rs:1466` the 5-constant
  root signature, `:4040` `emit_postbuild_batch`, wave caller `:2821`. The
  `record_stats`/`gs_matched` row 4 and the batched postbuild row 5 have no unit test on the
  fork either; the gate is a live BLAS wave / card time.
- **dstorage H1/H2 — COMPLETE.** `dstorage.rs:385` `half_pool`, `:392` `bcpack_cap`
  (`LVINUX_DSTORAGE_BCPACK_CAP=half|<n>`, default off), `:1006` `slow_arms`, `:1584` the
  slow-request line; tests `:4270` and the `half_pool` table case near `:4330`.
- **FG snapshot leak — COMPLETE in the checkpoint** (this corrects the earlier lane note).
  `host.rs:4818` `self.fg_snapshots.clear()` in `Deferred::clear`, counter
  `FG_SNAPSHOTS_HELD` `:1478/:4771/:4817`, the test-only bridge `:4845`
  `snapshots_after_a_reset`; the WARP test is in `streamline.rs:3569+`, asserting the count is
  1 while held and 0 after. The uncommitted move of the counter into `host.rs` changes no
  behaviour and compiles.
- **NAN_SCRUB bits/inf — COMPLETE.** `lower.rs:147-195` the three switches, `:4470+` the
  scrubs; `KEYED` 47 -> 49 in `shader_cache.rs:89-91`; tests `lower/tests.rs:1365+`,
  `size_tests.rs:449+`.
- **ANTI_FLICKER — COMPLETE.** `descriptor/host.rs:500` `neutral_fill(opaque)`
  (`0xFF808080` / `0x80808080`), fill loop `:523`, test `:8279`; on unless
  `LVINUX_NEUTRAL_OPAQUE=0`.
- **PAIRED_FOR (a-xmem) — COMPLETE code and tests, default off.** `lower/paired.rs` (committed,
  897 lines), `lower.rs:39/:861`, `analysis.rs:333-356` (`LVINUX_PAIRED_FOR` hash prefixes,
  `paired_named`), `emit/mod.rs:763/:926/:987` the `WAVE64-PAIRED` lines; tests
  `emit/paired_lower_tests.rs` (225 lines) and `paired_tests.rs` (74 lines) are in the
  checkpoint. `cargo check -p lvinux-shader --all-targets` EXIT=0 in 46.69 s
  (`/home/sanjxz/vic-static/audit-shader-check2.log`).
  Final (a-xmem, 2026-12-02): `cargo test -p lvinux-shader --lib --locked` -> 359
  passed, 0 failed, 2 ignored; the paired module 9 passed; `cargo xwin check
  -p lvinux-shader --all-targets` EXIT=0 and `-p lvinux` EXIT=0. Five sabotages
  red then restored: paired-first forced false; group_sync disabled; 
  supports_paired_lds forced true; unnamed program paired; name-length range
  widened. Phase A refusals: spilled program, group not filling console waves,
  loop back to entry, LDS >32 KiB, unsupported LDS ops, several-wave groups with
  branches+LDS/barriers, GROUP_SYNC=0 with LDS. Phase B deferred: several-wave
  groups with barriers on every way, returning/narrower/wide LDS ops,
  `ds_sub_u32` (this tree's Rmw has no Sub; the two targets use add/or only).
  Phase C (per-program cache key, `8ff0d5b`, seam `shader_cache.rs:396`) NOT
  landed: lvinux-gpu's test target is Windows-only and a key change would ship
  unverified; the switch is in KEYED (50 names), so toggling it retranslates
  everything. Uncommitted in this lane: the one-line `lower/paired.rs` clippy fix
  and `apps/lvinux/src/translate.rs` (hash threaded inside `translate_programs`).
- **R15 rows 2-3 (a-leila) — COMPLETE code.** `structure.rs:290` `sat_under_atoms`, `:352`
  `implies_atom`, diamond test `:2129`; `rayquery.rs:4944`
  `is_only_implicit_or_disjoint_outside` with its callers. Same shader test target, now green.
- **HLSL/DXC compile fixes — COMPLETE.** `hlsl.rs:65` `compile_for` (system compiler then DXC
  with HLSL 2018), used by `compose.rs:139-143`, `gpudetile.rs:178`,
  `upscale_fallback.rs:64`; without them the Proton picture stays black
  (`docs/linux-proton.md`, "black in-game picture").
- **pipeline diagnostics — COMPLETE.** `pipeline/host.rs:484-537`
  `LVINUX_PIPELINE_TRACE` (unbuffered per-build lines); `pipeline/make.rs:664-674`
  `LVINUX_RT_BIG_ASIDE`.
- **descriptor `kept_raw` mirror — in the checkpoint, unverified.** `descriptor/host.rs:216-224`
  the atomic mirrors, `:4650` `slots_showing`, `:6226` `shows`; no roadmap entry and no test or
  sabotage evidence found. It compiles (see the bin check below); treat it as an
  instrumentation change that needs a look before it is trusted.
- **`#542` quiet raw chains — COMPLETE.** `main.rs:167-180` `quiet_raw_chains`, called at
  `run.rs:348-352` before the device; sets `VKD3D_DISABLE_EXTENSIONS` with
  `VK_NV_raw_access_chains` added and prints what it did. Replaces R12's outer-env workaround.
- **profile in release — COMPLETE.** `lvinux-gpu/src/lib.rs:265-271` `frame_phase()` is a
  release stub; `lvinux-loader/src/crash.rs` and `lvinux-hle/src/lib.rs:38` are the matching
  cfg changes.
- **docs — `AGENTS.md`, `docs/linux-proton.md`, `docs/troubleshooting.md`, this ledger.**

**RESOLVED (2026-12-02): the bin compiles and the release build is green.**
`translate_programs` now computes the 16-hex hash from `bytes` inside
(`apps/lvinux/src/translate.rs:716`); the call at `:780` uses it. `cargo xwin
check --locked -p lvinux --target x86_64-pc-windows-msvc` -> Finished in
18.52 s, EXIT=0. Release build: `Finished release profile [optimized +
debuginfo] target(s) in 3m 28s`, BUILD_EXIT=0,
`target/x86_64-pc-windows-msvc/release/lvinux.exe`, 16,812,032 bytes, sha256
`8ddd669a52f0e194bec0d3262d6cbf85618b5006c0e1aab07e887b7e9d087652`
(`/home/sanjxz/vic-static/run-wave-20261202/build.log`). The historical E0425
(`hash` out of scope at `:777`, EXIT=101,
`/home/sanjxz/vic-static/audit-xwin-lvinux2.log`) was a-xmem's mid-edit state,
not a regression. One pre-existing tree-policy failure, not from this wave:
`cargo xtask policy` flags `crates/lvinux-shader/src/native.rs`, a 560-char
hex metadata fixture in the test `loose_metadata_reads_version_0x403`
(:1717-1723), from upstream `698ab79e` "Loose metadata version 0x403 (issue
3831)" (ancestor of main). CI does not run the full-tree policy, only the
staged hook, so it is not a build gate; it needs an upstream decision (history
rewrite or an allowed test fixture), not a follow-up commit.

### 2. Gates, in order

1. `cargo xtask policy` — tree hygiene (refused extensions, 640 KiB, long hex/base64).
2. `cargo xwin check --locked -p lvinux --target x86_64-pc-windows-msvc` — the run-wave
   compile gate: loader + hle + gpu + shader + bin for the real target. Currently EXIT=101 at
   `translate.rs:777`; must be EXIT=0 before the build. Isolate a red with one of:
   `... -p lvinux-gpu --all-targets ...`, `... -p lvinux-shader --all-targets ...`
   (host form `cargo check -p lvinux-shader --all-targets` is EXIT=0 now),
   `... -p lvinux-hle --all-targets ...`, `... -p lvinux-loader --all-targets ...`.
3. CI clippy gates, as runnable here (`cargo-xwin` has a `clippy` subcommand):
   `cargo xwin clippy --workspace --all-targets --locked --target x86_64-pc-windows-msvc -- -D warnings`
   and the same with `--all-features`. On CI these are native
   `cargo clippy --workspace ...` on windows-latest; the native Linux run only sees the
   portable subset.
4. `cargo test --workspace --locked` — the CI test gate (windows-latest). On this host the
   meaningful pieces are `cargo test -p lvinux-shader --lib` (unblocked now; needs a run) and
   `cargo test -p lvinux-loader --lib`. Known pre-existing host-only failure, not a
   regression: `prepare::tests::title_patches_check_before_they_write` reads
   `std::env::current_exe()` (an ELF here) and calls `prepare`, so it dies
   `Pe(Malformed("Unknown file magic"))` at `prepare.rs:437`; the test above it is
   `#[cfg(windows)]`, this one lacks the gate. Expect 15 passed / 1 failed.
5. `cargo xtask policy --staged` — the pre-commit hook, not a build gate.
6. Sabotage still applies before the wave is called green: card_time's const test is
   type-checked only here; log_runner's was shown red; dstorage's `slow_arms`/`half_pool` cases
   exist; the FG snapshot test is a WARP test gated on a device
   (`cargo test -p lvinux-gpu --features diagnostics`, Windows only) — do not count a Linux
   skip as green.

### 3. Build

```sh
cargo xwin build --release --locked -p lvinux --target x86_64-pc-windows-msvc
```

Artifact `target/x86_64-pc-windows-msvc/release/lvinux.exe`
(`docs/linux-proton.md:24-31`). `--locked` is mandatory: the lockfile is hashed into
`LVINUX_TRANSLATOR` (`lvinux-gpu/build.rs:24-28`), so churning it invalidates every user's
shader cache. `lvinux-gpu` only builds for `x86_64-pc-windows-msvc` (`windows`/`windows-sys`
under the target cfg; the Linux build is stubs). Record `sha256sum` and size, then
`install -m 755 target/x86_64-pc-windows-msvc/release/lvinux.exe
/home/sanjxz/vic-runs-keep/lvinux-runwave.exe` and hash again. The first start of new exe
bytes with frame generation on runs the automatic shader preload (the warm-up mark in
`play.rs`, called at `main.rs:664-667`): expect a long first start.

### 4. First run (baseline runner)

Preflight: `pgrep -a wineserver`; stop another prefix's server only with that prefix's
`wineserver -k`, never `pkill`, never another arm's server. Keep ~2 GB of the card free
(`nvidia-smi`) and pass `--set LVINUX_VRAM_BUDGET_MB=9500` on a 12 GB card
(`docs/troubleshooting.md`, "Stopping the game").

```sh
PROTONPATH="$HOME/.local/share/Steam/compatibilitytools.d/Proton-CachyOS-vkd3dm" \
WINEPREFIX="$HOME/Games/lvinux-prefix-cachyos/pfx" \
GAMEID=0 PROTON_LOG=1 \
VKD3D_CONFIG=descriptor_heap VKD3D_DEBUG=warn \
PROTON_ENABLE_NVAPI=1 PROTON_ENABLE_WAYLAND=1 WINEFSYNC=1 WINE_USE_EGL=1 \
umu-run /home/sanjxz/vic-runs-keep/lvinux-runwave.exe play \
  /home/sanjxz/Games/GTA6.Xbox.v1.0.2.1-CYBERLEEK/game_scarlett_master.exe \
  --framegen 2 \
  --set LVINUX_CARD_TIME=1 --set LVINUX_CARD_TIME_EVERY=1 \
  --set LVINUX_WAVE_WHY=1 \
  2> /home/sanjxz/vic-static/run-wave-<UTC>/stderr.log
```

- Game dir discovery: with no exe argument `play` looks for `game_scarlett_master.exe` beside
  lvinux.exe (`play.rs:39`, `:1242`). The binary lives in `vic-runs-keep`, so pass the dump
  path explicitly; nothing is copied into the title's folder.
- `--framegen 2` asks DLSS Frame Generation at 2x; without the flag it is off
  (`play.rs` `Play::framegen`). It sets `LVINUX_FRAMEGEN=1`, `LVINUX_FRAMEGEN_X=2` and
  `LVINUX_TEXTURE_ROOM_PERCENT=80` (`play.rs:523-535`).
- Every `LVINUX_*` goes through `--set`: `prepare` strips every inherited `LVINUX_*` not in
  `KEPT` (`play.rs:173-195`, `leftovers` `:1475`), merges `--set` at `:571` and writes the map
  into the environment at `:1471-1490`. An outer-env switch is silently discarded.
- Mute before it can be heard: in a second terminal, `pactl list sink-inputs`, then
  `pactl set-sink-input-mute <id> 1` for every new Wine input; re-check after the first menu
  and after any movie (inputs appear late), and keep them muted for the whole run. This path
  has no documented audio-off switch; the sink mute is the control.
- Driving via kwin-mcp: `session_start` (or `session_connect`), then `list_windows` — the
  window is titled `LVInux` (`host.rs:18872-18890`). **The account picker is gamepad-only on
  Proton/Linux**: Return and clicks do nothing; the keyboard stand-in maps **held Space** to
  A (8 ms poll, hold about a second) — `docs/troubleshooting.md`, "Stuck at the account
  picker". So use `keyboard_key_down` "space" -> ~1 s -> `keyboard_key_up`, not Enter. At each
  loading screen, `screenshot` (not black) and `list_windows` (window alive); note the UTC
  time.
- Close with `window_close` on the LVInux window. Expect
  `window closed: suspending the title` (`lifecycle.rs:1094`) then
  `title suspended; ending the title` (`:1102`). Never kill: NVIDIA 620.73.04 can NULL-deref
  in `btreeUnlink` on a killed client (`docs/troubleshooting.md`, "Stopping the game").
- Screenshots go to `/home/sanjxz/vic-static/run-wave-<UTC>/`; never commit them.

### 5. Log attribution

Log file: `$WINEPREFIX/drive_c/users/steamuser/AppData/Local/lvinux/logs/lvinux-nvidia-play-<YYYYMMDD>-<HHMMSS>-<pid>.log`
(`play.rs:642`, `:637`); `play` prints `Log: <path>`. Both `steamuser` and `sanjxz` resolve to
the same files on this prefix.

- Arm marker: line 1 `# console=... build=release switches: ...` (`play.rs:1364`) — every
  `--set` switch must appear there.
- Runner: `runner PROTONPATH=... WINEDLLPATH=... STEAM_COMPAT_*... GAMEID=... config_info:
  "<version>" | "<fonts>" | "<lib>"` (`lvinux-loader/src/lib.rs:107`). `config_info` line 1
  is the Proton version (`CachyOS-11.0-100`) and line 3 the runner's `files/lib/` path — the
  arm label.
- Raw chains: `Wine: VK_NV_raw_access_chains left off (VKD3D_DISABLE_EXTENSIONS=...)`
  (`main.rs:179`, stdout — the terminal capture, not the log file).
- Card time: `card time of a timed frame by kind ...` and
  `card time of a timed frame by title pipeline, the most first: ...`
  (`card_time.rs:246-264`), one line every two seconds of timed frames.
- Frame times: `frame times: N frames, median ... p95 ... p99 ... longest ...; ... over 50 ms,
  ... over 100 ms` (`host.rs:16160`).
- Shader cache: a miss is one `shader translated` line (stage, hash, ms; `pipeline.rs:203`) —
  count them with `grep -c 'shader translated'`; a hit prints nothing. Failures print
  `pipeline failures: ... shaders do not translate` (`pipeline/refused.rs:346`). The cache key
  includes `LVINUX_TRANSLATOR` and the 49 `KEYED` switches.
- FG/Reflex: `frame generation: asked from the settings menu` (times, kind;
  `streamline.rs:2926`); `Streamline: Reflex low latency on=...` (`:1298`);
  `DLSS Frame Generation: slDLSSGGetState after the present ... held=...` (`:2994`);
  `frame generation: 180 presents, ...` (`:3340`); `{version} frame generation: {on} presents
  ...` (`:3498`).
- dstorage: `dstorage: BCPack concurrency cap` / `cap off` (`dstorage.rs:400-403`);
  `dstorage, slowest request in the last ...` (`:1584`).
- Memory probes: `the card's memory by holder: ...` and
  `host copies of title memory: ...` (`host.rs:1017`, `:1030`), every 10 s.
- RT: `the ray-tracing structure builder runs: all of its programs have host pipelines`
  (`pipeline.rs:436`); `hardware RT budget ...` (`hwrt.rs:1942+`).
- Wave why (stderr, not the play log): `WAVE64-WHY group=... lds=... [...]`
  (`analysis.rs:1247`), `WAVE64-PAIRED ...` (`emit/mod.rs:763/:926/:987`), `WAVE64-RETRY ...`
  — hence the `2>` capture above.
- Pipeline trace: `LVINUX_PIPELINE_TRACE=<file>` writes an unbuffered line per build
  (`pipeline/host.rs:484-537`).

### 6. Checkpoint table

| after | concrete signal | pass / fail |
|---|---|---|
| launch | process alive; `list_windows` shows `LVInux`; log line 1 names the intended switches; `runner ... config_info` line 3 is the vkd3dm `files/lib/`; stdout raw-chains line | missing runner line or the wrong lib path = wrong arm, stop |
| account picker | screenshot; held Space advances to the game | no advance after three 1 s holds = try a pad, not Enter |
| first frame | `frame times:` appears; screenshot not black; `shader translated` lines tail off | black + no frame times = compile/HLSL path, check `pipeline failures` |
| menu | screenshot; no `pipeline failures`, no device loss | |
| RT / heavy frame | `the ray-tracing structure builder runs`; `hardware RT budget ...`; card time by pipeline shows the row | device loss or infinite backlog = stop, keep the log |
| DISPATCH_END split | `card time of a timed frame by kind` shows `dispatches X ms (N1)` and `end of a dispatch Y ms (N2)`; require `N1 == N2` (else the 4096-slot truncation), record the d9978 row Z | Z << 445 ms -> the bind row was inflated elsewhere; Y ~0 and N1 == N2 -> the dispatch owns the row |
| dstorage | cap line (`half`/n or off) and the slow-request line; compare over-250 ms/1 s counts with the previous run | counts rising with the cap on = the cap is not binding |
| NaN scrub | no NaN speckles at scene loads (`LVINUX_NAN_SCRUB[_BITS|_INF]` as set) | speckles = a scrub path was missed |
| anti-flicker | distant trees/foliage stable at scene loads; `--set LVINUX_NEUTRAL_OPAQUE=0` must bring the flicker back | no change either way = the stand-in is not used on that path |
| paired | stderr `WAVE64-PAIRED <hash>` for each `LVINUX_PAIRED_FOR` hash; `WAVE64-WHY` gives the reason; no refused shader | a named hash with no line = `paired_named` did not see the switch (check the `--set` line) |
| R15 rows 2-3 / hwrt 4-5 | RT scene renders; BLAS waves and postbuild work in card time; no `shader does not translate`; live RTAS capture | ghosting/artifacts or a refused shader = stop, dump the container |
| FG / Reflex | switch line has `LVINUX_FRAMEGEN=1 LVINUX_FRAMEGEN_X=2`; `asked ... times=2`; `Reflex low latency on=...`; per-180-present line shows frames shown > 0; `held=` returns to 0 and `all input snapshots are in flight` (`streamline.rs:1721`) never appears | held pegged > 0 or the refusal line = the snapshot fix is not bound; frames shown 0 with FG asked = check the queue path (`LVINUX_THIN`/`LVINUX_ASYNC_SUBMIT`) |
| close | `window closed: suspending the title`, then `title suspended; ending the title`; exit 0 | anything else = do not kill; wait for the watchdog |

## Run 3 hotspot analysis (a-sync)

Log `lvinux-nvidia-play-20261202-065153-360.log` (run 3, 06:51:53-07:24:19 UTC,
102,119 lines, 31 MB; closed with `window closed: suspending the title` at 07:24:18.006
and `title did not finish suspending in time; ending the title` at 07:24:19.019, no crash
or device-loss line). Over the run's 1,211 `frame times` lines the mean median is 418.3 ms;
the prison prologue sits at 379-670 ms. Line numbers below are as of the cited timestamp;
the log kept growing while it was read.

### The frame is card-bound and serial

07:24:04.805 `2.3 fps, 443.8 ms/frame (58.4 preparing: copies 23.9 ms 78.8 MB, textures
2.1 ms 41.4 MB; 338.2 on the GPU; 63.9 copying back 42.4 MB), 4731 draws/frame`.
07:24:16.519 `1.9 fps, 516.5 ms/frame (57.8 preparing: copies 21.9 ms 75.1 MB, textures
0.6 ms 8.5 MB; 404.4 on the GPU; 61.3 copying back 43.4 MB), 4734 draws/frame`.

The three parts are serial: prepare (CPU) -> the card -> copy back (CPU). The card is the
critical path, and it is saturated:

- 07:24:18.993, the card's clock per frame: `nothing of ours queued 0.0 ms (the card about
  100% busy by this count), 0.0 ms of that while the submitting thread was working (the
  card idle behind us) ... the submitting thread stood waiting for the card 450.5 ms`.
- 07:24:18.993, the relay: `18.5 flights landed in 16.5 landings by the thread that copies
  back ...; that thread waited 450.5 ms for the card with nothing to land and 23.8 ms for
  fetches of card copies' pieces`.
- `nvidia-smi` during the run: 11,731 MiB of 12,227 used, 100% utilisation, SM 2,865 MHz.

### Where the card's 410 ms goes

07:24:18.975, card time by kind: `409.7 ms in lists; indirect dispatches 255.18 ms (962),
dispatches 69.74 ms (2617), end of a dispatch 34.14 ms (2617), indirect draws 20.72 ms
(3915), draws 9.29 ms (298), alias copies 8.44 ms (78), mesh 4.59 ms (361), our argument
clamps 4.26 ms (158), our card steps ...`

07:24:18.975, card time by title pipeline: `indirect dispatches 223.85 ms (1 call) [compute
d9978c76c746d809] | dispatches 54.82 ms (193 calls) [compute 3cf39f4495b908d0] | indirect
dispatches 14.17 ms (1 call) [compute 982f3cccd5c04294] | draws 5.28 ms (1 call) [vertex
7affbd5bbaa830f3, pixel 6318f669e4f17d65] | indirect draws 4.38 ms (1 call) [vertex
e732a8b4bea4c0dd, pixel 456f02b52910aabc]`.

07:24:18.993, the card meter: `405.7 ms in the title's 204 lists and our present copies,
9.2 ms in 8 of our lists that bring the card's copies up to date`, plus the compare lists.

| what | ms/frame (516.5 ms frame) | share | evidence |
|---|---|---|---|
| one title compute dispatch, `d9978c76c746d809` | 223.9-247.7 (1 call) | 43-48% | by-pipeline, every line 07:03-07:24 |
| the title's other compute, `3cf39f4495b908d0` | 46.9-54.8 (155-194 calls) | 10-11% | by-pipeline |
| the title's dispatch executions and gaps (`end of a dispatch`) | 27.6-34.1 (2,617) | 5-7% | by-kind |
| the title's indirect draws + draws + mesh + indexed | ~35-45 | 7-9% | by-kind, by-pipeline |
| ours: alias copies, argument clamps, copies, read-backs, card steps | ~15-20 | 3-4% | by-kind |
| our lists per the card meter (copies up to date + compares) | ~9 + ~15 | 4-5% | card meter |
| CPU: preparing (incl. 21-26 ms staging copies) | 57.8-63.3 | 11-13% | fps line |
| CPU: copying back 43-45 MB | 52.6-63.9 | 10-12% | fps line |

The title's own command streams hold about 90% of the card's list time. One shader is half
of it: translated at 06:53:47.581 `shader translated stage="compute" hash=d9978c76c746d809
user_data=2 samplers=4 ms=2`, first bound at 06:56:07.220 `first bind pipeline=0x3e8a1980
frame=33534 stage="compute" size=14532 hash=d9978c76c746d809` (a title pipeline, not one of
ours), 0 calls at 06:56:19.769 (`3.92 ms (0 calls)`) and 223.9-247.7 ms (1 call) from
07:03:05.071 onward - one ExecuteIndirect per frame, stable through the prologue.

### The three hypotheses, ranked

1. **The title's own load dominates: yes.** ~360 of 410 ms of list time; the single
   `d9978c76c746d809` dispatch alone is 224-248 ms of every frame, ~45% of the frame.
2. **Our RT builder path is not the bottleneck.** Its budget (fields named at
   `crates/lvinux-gpu/src/hwrt.rs:1378-1383`, constants `:1163-1170`) at 07:24:16.519 is
   `deferred builds 5, rehydrates 1163, refits 0; per frame at most 4 given, 0 deferred;
   at most 0 waiting, 0 now; frames with a backlog 8; chunks 18156`: 4 of 256 builds a frame,
   nothing deferred or waiting, and only 8 frames since the start began with a backlog. Its
   GPU work is inside our lists (`9.2 ms` copies up to date + compares; `our card steps` and
   `our argument clamps` are 1-4 ms each). Its CPU input prep is real but off the critical
   path: `BLAS prep 61460 ms, TLAS prep 2452 ms` since start (07:16:28.151; BLAS 13,482
   built + 239,093 refitted + 19,080 TLAS builds over 32 min), about 21 ms/frame across
   worker threads, inside the 58 ms preparing and under the 450 ms card wait.
3. **Our CPU submit/relay is not on the critical path, but it is the largest removable
   block.** Preparing 57.8-63.3 ms and copying back 52.6-63.9 ms are serial with the card
   (57.8 + 404.4 + 61.3 = 523 against the 516.5 measured). The relay thread is idle 450 ms
   of the frame because the card is busy, not slow; the card never idles behind our submit
   work (`0.0 ms`). Removing all of it would take a 516 ms frame to ~404 ms, not below.

The prison prologue streams textures through a residency queue that is over its own line:
07:24:16.519 `2214 slots, 165 of them due ... 169 waiting for their memory, 9 uploaded in
part`, `textures made from their small levels for want of room ... since the start: 21578
... waiting to grow now 3500`, and `the texture queue's room: 9784 MB in use - 276 MB free
... = 9508 MB against a line of 7600 MB (80.0 % of a budget of 9500 MB ...): no room`. The
pass costs `116 ms in all` per 5 s, `106 ms asking what of a texture's memory is mapped`
(07:09:09.175) - ~23 ms/frame inside preparing, not the 400 ms.

### Top three optimization candidates

1. **`d9978c76c746d809`: find out whether our translation inflates the title's 224-248 ms
   dispatch.** It is the single largest lever in the frame. Anchors: translation at
   `crates/lvinux-gpu/src/pipeline.rs:203`, first bind at `pipeline.rs:567`, the indirect
   execution path in `crates/lvinux-gpu/src/indirect.rs`. Confirming measurements, same
   scene and settings, 60 s each, read the by-pipeline value: (a)
   `--set LVINUX_PAIRED_FOR=d9978c76c746d809` (paired lanes, switch at
   `crates/lvinux-shader/src/emit/mod.rs:744`, implementation
   `crates/lvinux-shader/src/emit/lower/paired.rs`); (b) `--set LVINUX_NAN_SCRUB=0`
   (`lower.rs:147-195`) to rule the scrubs out; (c) `--set LVINUX_HW_RT=0` to separate our
   RT state from the shader. Offline: the cache is keyed by the container's blake3
   (`LVINUX_CACHE_DIR`, `crates/lvinux-core/src/config.rs:107`); translate the container
   and check the DXIL for `dx.op.rayQuery*`/`TraceRay` - the log's `ray queries ... per
   frame 4.3 dispatches all lifted` does not name hashes, so whether this dispatch runs our
   lifted traversal is still open.
2. **Overlap the relay's copy-back with the next frame (potential 40-60 ms, ~10%).**
   Anchors: `crates/lvinux-gpu/src/host.rs:7525` (the relay line), `:5091 relay_exact`,
   `:5115 relay_copy`, `:1298` (the "copying back" label). The arm has `LVINUX_RELAY=2
   LVINUX_RELAY_COPY=1` and `LVINUX_RANGE_MEMO=0`; the relay lands 43-45 MB in 52-64 ms
   after the card drains, while it sat idle for 450 ms beforehand. Confirming measurements:
   `--set LVINUX_RANGE_MEMO=1` (the memo line `ranges of copies known as taken whole ...`
   should stop reporting the last-and-longest-only mode) and `--set LVINUX_RELAY_COPY=0`
   as an upper bound on the copy-back's share; compare the fps line's `copying back` and
   `preparing`, and frame time. The code change is to start each landed flight's copy-back
   as it lands, not after the frame's last one.
3. **Get texture residency back under its line (potential 20-40 ms, 5-8%).** Anchors:
   `crates/lvinux-gpu/src/host.rs:16637` (the room line), `:16614` (the queue line), the
   pass line beside them, `crates/lvinux-gpu/src/texture/ahead.rs`. At 07:24:16 the queue
   is 9,784 MB in use against a 9,500 MB budget with 276 MB free, 169 slots waiting for
   memory, 21,578 small-level textures and 3,500 waiting to grow; 2,080 first uploads were
   refused by an explicit byte limit (07:09:09.175). Confirming measurements:
   `--set LVINUX_VRAM_BUDGET_MB=11000` and `--set LVINUX_TEXTURE_ROOM_PERCENT=70`; the
   room line should stop saying "no room", the small-level growth should slow, and the
   pass ms and the fps line's `textures` ms should fall - check `nvidia-smi` stays under
   ~12,000 MiB (the run peaked at 11,731 of 12,227). Frame time moves only if streaming is
   on the critical path, so read both the pass ms and fps.

### What not to chase

- The RT budget: not binding (4 of 256 builds a frame, 0 deferred, 0 waiting, 8 backlog
  frames in 32 min).
- The descriptor/heap path: 19.8 ms/frame in the heap-record line (11.6 asking, 5.0
  reading, 2.6 making) plus a 6.3 ms write watch - real, but 4-5% and inside preparing.
- Frame generation and Reflex: DLSS 1.00 upscalings per frame, DLSS-G 2 presents on / 0
  off, 4 frames shown, `held=0`, Reflex on - no cost visible in these lines.

## Sources
- `/home/sanjxz/vic-research/foxhound` (survey + PR sweep).
- `https://portwatch-vi.xyz/#watchlist` (race ranks, DMCA state, 2026-12-02).
- Codeberg `TrustNo1-Coder/Darner` (`a7d321b`), GitLab
  `BoyfriendOfMandy/lvinux-linux-nvidia` (`8ef3456`), `FermataRest/NVIctory`,
  `kozmic-group/lvinux-nvidia-turing` (a-mandy, 2026-12-02).
- `/home/sanjxz/vic-research/revictory` (survey + 5-PR sweep, HEAD `925ac0a`).
- `/home/sanjxz/vic-research/xmem` (survey + 41-PR sweep, HEAD `f7f0360`).
- `/home/sanjxz/vic-research/leila` (32-patch series on V engine `9300875`, HEAD `2cbc272`).
- `/home/sanjxz/vic-research/mandy` (`d3d12/docs/findings.md`, `d3d12/docs/switches.md`).
- `/home/sanjxz/vic-research/sandbar` (`docs/memory.md`, `docs/findings.md`, `README.md`).
- `/home/sanjxz/vic-research/vesper` (`docs/ray-tracing.md`, `README.md`; GPL-3.0,
  v0.9.1 `78f54f7`).
- `/home/sanjxz/vic-research/nlvinux` (HEAD `5a4f6d30`; software-RT sibling).
- `/home/sanjxz/vic-research/eikkapine` (jaxe, `a60ac13`; xmem lineage re-badge).
- vkd3d-proton README/CHANGELOG 3.1, issue #1922, `libs/vkd3d/command.c`;
  TechPowerUp RX 9070 XT Windows-vs-Proton; Phoronix descriptor-heap/NVIDIA-595
  pieces (a-sync).
- Web (a-revictory): NVIDIA June 2026 path-tracing whitepaper
  (`NVIDIA-RTX/Whitepapers/pt_performance_whitepaper`), NVIDIA RTX ray-tracing best
  practices and practical-tips blogs, Microsoft DXR 1.1 post, HLSL `for` attribute
  reference, vkd3d-proton 3.1 release notes.
- Web (a-rt-tech, 2026-12-02): Tellusim RT-pipeline vs RayQuery benchmark (1600x900,
  RTX 3080: 0.58 ms pipeline, 0.60 ms RayQuery, 4.92 ms compute traversal - the
  traversal API is not the loss); Microsoft SM 6.4 feature list (`dot4add_i8packed/
  u8packed`, `dot2add` on half2; no packed-int16 dot - a premise correction); NVIDIA
  RTX best practices (AS build/update <=2 ms/frame, `PREFER_FAST_TRACE`, BLAS
  compaction). CUDA graphics interop (`cuda-programming-guide/04-special-topics/
  graphics-interop.html`: Direct3D[11-12] supported). None of it reaches d9978,
  which has no RayQuery intrinsics (R1d); the AS-build advice meets an already
  off-critical-path builder (`:3094`).
- `/home/sanjxz/vic-research/lowtide-vi` (structural twin-model reference; a-sync).
- Our measurements: `/home/sanjxz/vic-static/run-notes-20261201.md`, `docs/hdr.md`,
  `docs/findings.md`.

## Shader-translator watch, 2026-12-02 (a-shader-rt, read-only)

PortWatch live fetch timed out (curl 28 after 40 s); the 2026-12-02 table above
stands. GitHub `fxceless/victory-fork` is DMCA 451; its one named translator
change (`854f57ff`, console lanes take their threads from a group counter) is
already ours (`d12eb1b2`, PR #30; tests `emit/folded_tests.rs:563`,
`emit/wave64_tests.rs:1520`). `Keel62155/LVInuxUnified` is an aggregator
(feature bullets only; no translator delta surfaced). Five clones scanned:
`gitlab-linux-nvidia` (`718d914`), `dakisback2` (`f8d48a9`), `revictory`
(`925ac0a`), `nlvinux` (`5a4f6d3`, docs only), `sandbar` (`9de6e35`). Ranked by
expected effect here; no source edited in this lane.

1. **sandbar `a7a7c36` — PAIR_FIRST, GUARD_LIVENESS, LDS_BATCH** (trustno1-coder,
   cherry-pick of `398fdaff`; not in `/home/sanjxz/vic-research/darner` at HEAD —
   `git cat-file` fails there). Measured on the fork: tiled-shadow DXIL totals
   `191ecaed` 38,919 -> 17,904, `ab5455fc` 46,857 -> 21,923, `65de113e`
   29,292 -> 13,544 (PAIR_FIRST); `guard_select` 4,717 -> 3,228, 5,878 -> 3,454,
   3,449 -> 2,765, and 17,904 -> 16,137 etc. with PAIR_FIRST; LDS_BATCH on
   `b8f3b797`: 20,223 -> 5,823 DXIL, barriers 1,637 -> 37. Premise:
   `rg LVINUX_PAIR_FIRST|LVINUX_GUARD_LIVENESS|LVINUX_LDS_BATCH crates apps`
   is empty; our paired form is `emit/lower/pair.rs` + `paired.rs`
   (`LVINUX_PAIRED_FOR`, a-xmem's Phase A), not this module set. Port surface:
   fork `emit/lower/keep_old.rs:1-292`, `emit/lower/lds_batch.rs:1-111`,
   `lower.rs` +48, `emit/mod.rs` +57, `oracle64.rs` +270 (test support),
   `shader_cache.rs` +5 (KEYED 50 -> 53). All three switches are off there and
   its checks are ignored random-world equality tests (`keep_old_tests.rs`, 405
   lines): needs our own A/B.

2. **dakisback2 `3cc3b70` — vectorised cbuffer loads, zero-sign stripping,
   surgical `structure_wide`.** Measured (RTX 5080): Wave32 top-28 census
   -8,198 DXIL insts (-2.71%), cbuffer loads -7.85%, GTA 6 v120 GPU busy
   -0.42..-1.28 ms/f, 0 regressions. Premise: `known_low_bits`, `cbuffer_dwords`,
   `strip_zero_sign`, `compute_need_zero_sign` are absent; ours is the scalar
   `cbuffer_dword` (`emit/lower.rs:8462`), with exact max/min/med3 (`d08360e3`,
   `emit/lower/minmax.rs`) and `structure_wide` (`structure.rs:620`) already
   present. Port surface: fork `emit/lower/mem.rs:1817` (`cbuffer_dwords`; 152
   lines changed), `emit/bitcode/opt.rs:447` (`known_low_bits`), `:609`
   (`strip_zero_sign`), `:956` (`compute_need_zero_sign`; 777 changed),
   `emit/mod.rs` +46, `lower/io_ops.rs` 6.

3. **gitlab-linux-nvidia `2d2547d` — CVT saturation and `s_lshl*_add` SCC carry**
   (from mandy `1341d658b`). Premise: our `v_cvt_*_f32` is a plain DXIL cast
   (`bitcode.rs:1244`; `Cast::FpToSi = 4`, `FpToUi = 3` at `:108-109`), with no
   clamp before it despite the comment at `lower.rs:10408`; `s_lshl{1..4}_add_u32`
   returns `(value, None)` (`lower.rs:7870-7875`), leaving SCC stale where the
   console sets the 64-bit sum's carry. Port surface: fork `lower/int_edges.rs:1-75`
   plus `lower.rs` 27 lines; `LVINUX_CVT_SATURATE`/`LVINUX_LSHL_ADD_SCC`, on and
   keyed there. Evidence is tests only (dxil_tests on Linux, mandy's valu_tests on
   Windows); no fps claim.

4. **ReVIctory `925ac0a` — global_load cluster coalescing.** Premise:
   `try_global_load_cluster`/`memory_handle_uniform` absent here; rev
   `emit/lower.rs:4011-4016` (`memory_handle_uniform`, 9 lines) and `:4180-4320`
   (`try_global_load_cluster`, ~140 lines). Its `emit/intersect.rs` (756 lines
   added in that squashed commit) is already reflected in our
   `emit/intersect.rs:1-821` (`bvh_memory`, `bvh_second_words`, `bvh_test_box`,
   `bvh_triangle_words`, `bvh_triangle`), and its RT path is
   `LVINUX_BVH_BUILDER=1`, which this project does not run (host BLAS/TLAS,
   R16). Measured evidence in the commit is CPU-side (GetWriteWatch ~12 ->
   ~5.1-5.7 ms) and RT-scene fps; no GPU-busy figure for the shader change.

5. **gitlab-linux-nvidia `b34cd19` — whole-wave sections after an unmatched
   saveexec** (`emit/wave.rs` +66). Ours has the section machinery
   (`emit/wave.rs:1-2`, `:160-163`); the unmatched-saveexec case is not
   confirmed present. Evidence: the wave64 OR-reduction test only; low.

NAN_SCRUB per-channel: the fork's own `size_tests` test does not discriminate
`floats.contains_key` from unknown bits. Its only float-made cases are
`v_mul_f32` 0 x infinity and 2 x +/-infinity, where broad and narrow agree
(canonical NaN -> 0; +/-infinity -> held under `NAN_SCRUB_INF`, else 0); every
narrow-specific expectation (all-ones and `0x7F800001`/`0xFF800001` kept) comes
from `v_mov_b32` immediates, which are not in `floats`. Keep ours
(`scrub_nan_bits` for all four channels, call site `lower.rs:13195`); the
residual divergence is a float-made non-canonical NaN payload, which no test
covers.

Gate note: `cargo test -p lvinux-shader --lib` is 358 passed / 1 failed
(`emit::lower::rayquery::tests::disjoint_outside_recognizes_atom_phi_else_branch`,
`rayquery.rs:7849`, another lane's uncommitted file); the KEYED coverage test now
reads a real switch list but fails on the stale `LVINUX_ORACLE_RUNS`
`NOT_TRANSLATION` entry (`shader_cache.rs:1089`) left by revert `a1fe8350`.

## First run wave, 2026-12-02 (lead, live)

Run 3 is the good arm: exe `lvinux-runwave.exe` 16,812,032 B, sha256
`8ddd669a52f0e194bec0d3262d6cbf85618b5006c0e1aab07e887b7e9d087652` (checkpoint
`72f31f2f`), launched `06:51:53Z` in the kwin-mcp virtual session
(`wayland-mcp-1684-1796194231`, 2560x1440, live desktop untouched), switch map
line 1 plus `runner PROTONPATH=... config_info` line 2. Audio: the game's
streams (application.name `lvinux-runwave.exe`) are muted; the previous blanket
mute loop is stopped and nothing else is muted.

Switches: `--framegen 2`, `LVINUX_HW_RT=1`, `LVINUX_DXC=C:\users\steamuser\AppData\Local\lvinux\nvidia-sdk\dxc\dxcompiler.dll`,
`LVINUX_VRAM_BUDGET_MB=9500`, `LVINUX_CARD_TIME=1 LVINUX_CARD_TIME_EVERY=1`,
`LVINUX_WAVE_WHY=1`.

Checkpoints (all from that log, `lvinux-nvidia-play-20261202-065153-360.log`):

| after | signal | result |
|---|---|---|
| runner | line 2 `runner PROTONPATH=...`; line 1 switch map has `LVINUX_DXC` | pass |
| helper shaders | `rg -c 'DXC failed too'` | **0** (run 2, launched without `LVINUX_DXC`, failed 7 of them `Module not found` and showed a black picture — the switch is mandatory on this runner) |
| account picker | held Space ~1.3 s advanced to the artwork/loading screens | pass |
| preload/cache | 2,957 `shader translated`; `building a host pipeline` 2,874 and flat over 20 s | done |
| first 3D scene (prison prologue) | screenshot renders the cell, window, posters; `DLSS per frame: 1.00 upscalings ... (1046 by DLSS so far)` | pass |
| FG/Reflex | `slDLSSGGetState ... presented=2 ... held=0` repeated; `DLSS Frame Generation: 4 presents ..., 8 frames shown (status 0x0)`; `Reflex low latency ... on=true code=0 result="ok"`; `NvAPI_D3D_SetReflexSync ... error -3` is the Proton-shim `NVAPI_NO_IMPLEMENTATION` the a-mandy lane explained | pass |
| RT | `hardware RT budget ... chunks 4130 -> 7484, past the budget (postbuild/copy) 4934 -> 6045, backlog 8/8` | builder live |
| card time split | `dispatches 87.46 ms (3373)` vs `end of a dispatch 40.14 ms (3373)`; `indirect dispatches 259.76-261.23 ms (956-958)` | N1 == N2, no truncation |
| dstorage | `requests over 250 ms: 0 plain, 0 BCPack`; slowest 7-10 ms | pass |
| pipeline failures | `pipeline failures: 0 host pipelines failed (none), 0 shaders do not translate` | pass |

Open at this checkpoint: the prologue scene runs 235 ms/frame (4 fps, FG 8 fps)
and rose to 425-550 ms/frame as more BLAS chunks arrived; card time puts
259.76 ms of 425.2 ms in indirect dispatches (956 calls), 71.11 ms in dispatches
(2,779), 30.52 ms in end-of-dispatch (2,779). RT is on and behind (backlog
8/8 frames), so this is the optimization-phase datum, not a functional failure.
This run is still live; the wave continues to the menu/gameplay and the
`all effects` arms (MFG 4X, FSR3 once the FFX DLLs are fetched).

### Run 4: the playable arm (07:25:43Z, `run-game-c.sh`)

`--res 1440 --dlss performance --framegen 2` plus `LVINUX_HW_RT=1`, the DXC
path, `LVINUX_VRAM_BUDGET_MB=4500`, `LVINUX_SPARE_BLOCKS=2`,
`LVINUX_SWEEP_AHEAD=1`, `LVINUX_LATE_WAIT_LISTS=256`,
`LVINUX_NARROW_BARRIERS=groups`, `LVINUX_CARD_TIME=1`, `LVINUX_WAVE_WHY=1`.
Log `lvinux-nvidia-play-20261202-072547-360.log`.

Functional arms, all pass at the PROLOGUE screen: DLSS `1.50 upscalings by
DLSS, 0.00 failed` per frame (1,751 by DLSS so far), DLSS-G `2-3 presents with
it on, 0 off, 6 frames shown by it (status 0x0)`, RT bound (`first bind
pipeline=... hash=d9978c76c746d809 frame=29637`), DXC `0 failed`, picture
correct (the prison prologue, not black).

Warm-up: the first scene ran 4.7-6.6 s/frame for ~2 minutes while the cache
filled (`translated=2860 pipelines=2493`; the run-4 switches change the
translator's key), settled to 290-370 ms, then rose to 611.5 ms/frame
(`1.6 fps ... 64.8 preparing, 345.4 on the GPU, 73.5 copying back 58.5 MB,
6996 draws/frame`) as the camera moved in and draws/frame grew 4,731 -> 6,996.

Hotspot: `d9978c76c746d809` is 124-132 ms (1 call) — about half its run-3
224-248 ms — and a second indirect dispatch is 93-118 ms (1 call), so the
prologue is still card-bound on the title's raymarch, not on our submit path.

Measurement caveat: this run shared the box with another project's session
(8x `gen_parity_cases.py` and a cargo build, load average ~19 on 16 cores),
so the CPU-side parts (preparing, copying back, relay waits) are inflated and
the frame times here are an upper bound. The GPU-side lines are unaffected.

Note on defaults: run 4 uses the runner built at `72f31f2f`, which still has
the old play defaults (`LVINUX_SAMPLED_MARKS=1` - visible in its own log's
`texture slots shaders sampled (LVINUX_SAMPLED_MARKS=1, VRAM)` line - and
`LVINUX_LEAVE_OUT=02384a60fda6f2d0,731a39171b568298`). The SandBar port that
landed in the tree after it (play.rs: no leave-out default, SAMPLED_MARKS=0;
fork measurement 62.8 -> 52.1 ms card frame, RTX 3090 native 1440p) has not
been exercised by any run yet: it needs a rebuild of `lvinux-runwave.exe`.

### Run 4 hotspot analysis (a-sync)

Read of `lvinux-nvidia-play-20261202-072547-360.log` through
08:07:01.808547Z (line 117,105); the run was still live and the log still
growing at the read, so every count below is a cut-off, not a total (the log is
append-only, so the line numbers are stable). The lead's numbers above hold;
this refines them and corrects two premises: the second indirect dispatch is
not new in run 4, and d9978's 124-132 ms is its settled value only from
07:37:29 on - for the first six minutes of the scene it ran at 4-5 ms. Run 5,
below, was launched after this analysis; it names both programs and shows
neither is wave64, so the paired arm was never in play. Run 7 then ran the
budget arm and collapsed c519. Where they answer an arm, this section defers
to them.

Method. Both runs' `card time ... by title pipeline` lines come from one meter
(`crates/lvinux-gpu/src/card_time.rs:230-264`): at most one line every 2 s,
"the most first", top 16 by card time; each value is the average per timed
frame over the window and the call count is per timed frame. Run 4 times one
frame in 60, and in the scene (2-4 fps) that puts one timed frame in a window,
with lines 20-30 s apart; run 3 ran `LVINUX_CARD_TIME_EVERY=1`, so its windows
average the ~4-8 frames timed in 2 s. Run-4 values are single frames, run-3
values are window averages. Absence from a line means "not in the top 16 of
that window", not "not dispatched" - which matters for a 2 ms pass in a 400 ms
frame.

| pipeline | container (both runs) | run 3 `...065153...` | run 4 `...072547...` |
|---|---|---|---|
| `d9978c76c746d809` | compute, 14,532 B, user_data=2, samplers=4 | n=812, avg 193.64, max 433.25 ms; translated line 6976 (06:53:47.581856), bind line 20114 (06:56:07.220085, frame 33534) | n=82, avg 99.41, max 140.68 ms; translated line 7928 (07:27:59.407053), bind line 17439 (07:29:37.038907, frame 29637) |
| `c519f7a7946e3702` | compute, 2,616 B, user_data=1, samplers=0 | n=64, avg 1.61, max 2.70 ms; translated line 2617 (06:52:25.457091), bind line 18823 (06:56:04.517184) | n=83, avg 100.29, max 179.92 ms; translated line 2923 (07:26:29.994911), bind line 16125 (07:29:35.179807) |
| `3cf39f4495b908d0` | compute, ~193 calls/frame | n=812, avg 54.10, max 94.67 ms | n=82, avg 40.74, max 64.55 ms |
| `3a79195f06d3ed85` | compute, ~200 calls/frame | not in the top 22 | n=81, avg 9.70, max 13.60 ms |
| `4a05640ec16718ad` | compute, ~64 calls/frame | not in the top 22 | n=81, avg 8.39, max 14.70 ms |
| `f22a76fcb967ee59` | compute, 1-2 calls/frame | not in the top 22 | n=83, avg 7.30, max 16.12 ms |
| `82a2ad6d07417d36` | compute | n=812, avg 8.77, max 17.40 ms | n=83, avg 6.01, max 18.12 ms |

Run 3's top 16 also held `982f3cccd5c04294` (n=498, avg 13.79), `ec982aaadc623a49`
(n=140, 11.94) and one-offs `811ec8279c97c1f6` 50.77 and `b58eb3ca6ee46427`
11.84 (n=4). Run 4's one-offs are load frames: `19e215b47ff9112a` 33.85,
`b58eb3ca6ee46427` 30.41 (n=2), `dd24ff46af3ae6ee` 19.21, `52e4d3db5aca7758`
11.08 (n=2). The run-4 line at 07:53:05.910676 (line 83367) is a fair settled
picture: d9978 124.18 (1), c519 87.49 (1), 3cf39 32.79 (194), 3a79195 11.75
(200), 4a0564 7.65 (64), 12eae 6.55 (240), f22a76 6.53 (1).

Correcting the run-4 note above: `c519f7a7946e3702` is the same container run 3
translated and bound (same hash, same 2,616 B, same `user_data=1 samplers=0`),
and in run 3 it never exceeded 2.70 ms in any window it reached - in the
loading phase (06:58:48-07:01:19) it was listed every window at 1.19-1.92 ms.
Run 4's *minimum* (3.42 ms) is above run 3's maximum. The 100 ms is new
behaviour, not a new shader.

The two phases. Both runs show a step in d9978 when the title turns its heavy
pass on, and nothing in our log changes at either step (run 6, below, puts the
same switch at 08:55:35 with the same view on screen and no first bind, so the
selector is progressive within a scene rather than a scene cut; and c519 is
heavy on both sides of run 6's switch, medians ~95 and ~107 ms, so the phase
split explains d9978 only):

| | run 3 | run 4 |
|---|---|---|
| A | 06:56:13-07:01:19: d9978 3.92-13.80 ms, c519 1.19-1.92 | 07:31:23-07:37:03: d9978 4.28-5.47 ms, c519 3.42-130.58 (typically ~100) |
| step | line 42163, 07:01:35.866164: d9978 253.98 | line 45495, 07:37:29.873304: d9978 131.56 |
| B | 07:10-07:24: n=415, avg 234.96, max 329.36; by kind (07:24:16.921425): 424.5 ms in lists, indirect dispatches 246.35 (990), dispatches 84.03 (2,747), end of a dispatch 36.11 (2,747) | 07:37:29-08:06:44: d9978 120-141 (124.84 on the last line, 116435); by kind (line 113110, 08:05:21.698856): 496.0 ms in lists, indirect dispatches 282.47 (960), dispatches 169.56 (3,102), end of a dispatch 11.29 (3,102) |

The step frame in run 4 (line 45494, 07:37:29.873222) is atypical - only 269
direct dispatches against ~3,000 in the windows either side - so single frames
vary; compare phase averages, not one line. The phase-B average ratio
(234.96 -> ~125 ms, 0.53) against the pixel ratio (960p -> 720p internal,
0.5625) is consistent with d9978 being resolution-bound, but run 5's
cheap-state lesson (below) makes the state a confound: it is a resolution
effect only if both phases ran the same state, which no run has shown. The two
runs also cannot be compared outside their phases.

What `c519f7a7946e3702` is. Run 5 (below) names it from
`cache/pipelines/known-shaders.bin`: `CS_IrradianceCache_GatherCopy_52377859`,
a gather-copy for a GPU irradiance cache. That fits every line we have: one
resource record, no samplers (buffers only), 2,616 B of DXIL (a short loop),
issued once per frame as an indirect dispatch whose grid the card produced
itself - the gather list - and a cost that is work per dispatch, not shader
size. As far as our lines can see it, cost sits around 100 ms in most windows
(3.4-179.9 across the run) in both phases at 4.7k-7.2k draws/frame, while the
texture-refusal rate moved 14-35k per report and the
BLAS set was trimmed once at 07:31:47 (4,708 -> 2,540, 2,551 evicted, 217 MB
of a 450 MB budget) without c519 moving. What does separate run 4 from run 3 is
the switch set: `VRAM_BUDGET_MB=4500` (run 3: 9500), `SPARE_BLOCKS=2`,
`SWEEP_AHEAD=1`, `LATE_WAIT_LISTS=256`, `NARROW_BARRIERS=groups`, and DLSS
performance instead of quality.

Two explanations, both cheap to separate:

- H1, ours: the interval includes a wait our submission created.
  `NARROW_BARRIERS=groups` skipped 20 and narrowed 629 barriers per frame
  (07:37:15.101215), and `SWEEP_AHEAD`/`LATE_WAIT_LISTS` move when the title's
  buffers are ready; a dispatch whose producer was late waits inside its own
  interval on the card. Not run; deprioritised below.
- H2, the title's memory regime: at 4,500 MB the title streams harder and may
  re-gather its irradiance cache every frame instead of amortising over
  frames - run 4 refuses 14-35k first texture uploads per report against run
  3's 3,219, and the RT budget evicted 2,551 BLAS chunks the moment the scene
  opened (run 3, at 950 MB, evicted 0). **Confirmed by run 7** (below), on run
  6's binary with only the budget changed: c519 vanished from every top-16 line
  (threshold ~2.5 ms; run 6: 37.94-135.59 ms) and the by-kind total fell to
  68.8-100.4 ms against run 6's 388.6-433.7. **Scene-matched and settled**: run
  7 repeated run 6's own yard shot (5,382 draws, inside run 6's 3,575-7,174),
  c519 has zero card-time samples in the entire run, by kind 75.1-80.3 ms
  against 388.6-433.7, at 9.4-10.1 fps and 99-107 ms. The budget is a cap, not
  a target: `min(driver budget, setting)` (`host.rs:18210`), so 9,500 is
  effectively off (observed 8,862 of 8,875 MB) and 4,500 is pathological -
  the playable arm must not set it low.

A/Bs, one variable each, same scene, phase-matched (after the 07:37-style step
is on), with `LVINUX_CARD_TIME_EVERY=1` for a minute so each line is one
frame:

**Run 6 adds the missing half: the title is over its texture room line and the
prologue never reaches gameplay.** The pool reads `7755 MB in use - 602 MB
free in texture blocks` at 09:02 and `no room, new textures wait` from 09:13
on; 2,067 first-upload room decisions were refused. Meanwhile the title stays
at 353% CPU and keeps copying 47-78 MB/frame (the preparing line's 60-100 MB),
so it is streaming, not blocked on a wait - but the picture holds one
prison-yard shot for 40 minutes, and Enter, Escape, W and a left click all do
nothing while our F1 overlay opens (input reaches the window). That is the
same lever as H2, and it is now the single-variable A/B run 7 is taking:
`VRAM_BUDGET_MB=9500`, nothing else changed, same binary (`4a8d8494`). If the
pool stops refusing and c519 falls to run 3's 1-2 ms, H2 is confirmed and the
playable arm's budget is the first thing to change. **Run 7 answered it: c519
is gone from every top-16 line** (below).

The original A/B list, for the record:

1. `LVINUX_NARROW_BARRIERS` unset (run 3's barrier policy). If c519
   collapses, H1 - and that is a submission bug worth more than the
   optimization it was meant to buy.
2. `LVINUX_SWEEP_AHEAD=0`, `LVINUX_LATE_WAIT_LISTS` unset.
3. `LVINUX_VRAM_BUDGET_MB=9500` with the rest of run 4's set. If c519
   collapses, H2, and the playable arm's budget floor is the lever. **Run 7
   ran this: c519 is gone** (threshold ~2.5 ms) and the yard repetition is
   scene-matched (5,382 draws), so H2 is settled; 4,500 is a pathological cap
   (`host.rs:18210`), never a playable setting.
4. `--dlss quality` in run 4's set: d9978 should go to ~230-240 ms and c519
   should not move. Still open: run 7's d9978 was in the cheap state
   (3.76-4.91 ms), so there is no quality-mode sample in the heavy state.

Run 5 ran with `LVINUX_PAIRED_FOR` for both hashes, but both are wave32, so
the paired branch never ran and its samples are the same code as run 4's (after
a forced retranslation). Its c519 samples (7.5-112.9 ms) therefore do not
settle H1/H2; item 3 is answered by run 7, and the rest stand as written.

Reading the two programs without a run. The names are settled (run 5); what is
still missing is the code view the state and cost questions need.
`lvinux translate <game dir>` walks files, finds
containers (`apps/lvinux/src/shader.rs:15-47`) and hashes each container
exactly as the runtime names it (`apps/lvinux/src/translate.rs:630-632`);
`LVINUX_TRANSLATE_ONLY=<hash,...>` keeps only those, and
`LVINUX_DUMP_MATCH=<dir outside the repo>;<hash>|<hash>` writes the matching
containers as `<name>.<hash>.cdxil` (`translate.rs:660-677`). Then
`lvinux shader-info <file> --verbose --disasm` reports the layout and the
decoded native instructions (`apps/lvinux/src/main.rs:412-421`): look for
`image_bvh64_intersect_ray` (a traversal shader), buffer atomics/append, and
where the dispatch grid comes from. Caveats: the CLI must be a host binary
(`cargo run -p lvinux -- ...` on Linux, or the Windows exe under the same
prefix); the scan reads the game directory (hash what is needed, keep dumps
outside the repo); and `LVINUX_DUMP_PSO` (`crates/lvinux-gpu/src/device.rs:631-666`,
parsed by `pipeline.rs:1421-1431`) is the in-run alternative but holds only the
first 600 calls of the two `Deserialize*PipelineStateX` methods, so it contains
these two only if the title created them through those calls.

Ranked work, re-ranked on run 7's light window (09:22-09:33: 9.7-10.3 fps at
97-103 ms; card time 73.9-86.1 ms in the same frames, 2,575-3,165 dispatches a
frame). The GPU arms drop down this list: d9978 is 4.2-4.3 ms there and the
GPU's ~80 ms is spread over the title's whole draw/dispatch volume, not one
hotspot.

1. The copy-back/relay path, by a wide margin on the CPU side: 53.2 ms landing
   against 58.7 ms preparing at 09:28, the two co-longest CPU chains, and it
   has a named, bounded overlap - 16.0 ms of fetch waits that can hide under
   the 30.2 ms merge (section below). Its ceiling is the GPU floor (~80 ms,
   ~12 fps), not 20 fps: the frame line's "5.4 on the GPU" is not the GPU
   (section below).
2. The submitting thread's refresh sweep: 26.4-36.3 ms of the 58.7-85.0 ms
   preparing (three reports, 09:28:44-46), 36-37 flushes of 9,458-9,767 lists,
   of which 7,958-8,356 are "known to copy nothing (by page selection)"
   (`preparing per frame` line, `host.rs:13544`). Bigger than the copy-back's
   hideable part, same window, no GPU risk.
3. c519 is answered (run 7, scene-matched): at 9,500 MB it is gone, so the
   4,500 MB budget was the cause. Mechanism (a-mandy): the same cap also
   zeroed the title's card windows (`shadow.rs:768`), so this shader's list
   and records were read over the bus every frame; see the run-7 section. The
   open item moves to the playable arm's memory plan - the budget the title
   can hold, and why the observed budget reads 8,875 MB when the switch says
   9,500 (it is `min(driver budget, setting)`, `host.rs:18210`) - not to
   c519's own code, and 4,500 is never a playable setting.
4. d9978's cheap and expensive states: deprioritised for the light window,
   but it is the whole of the late window - from 09:34 card time is 188-206 ms
   in a 187-206 ms frame and d9978's indirect dispatch is 103.8-116.4 ms a
   frame. The question stands: what selects the state (a count buffer the
   title builds, an effect-enable flag, a resolution change), and can the
   expensive state be left correctly? An arm for the heavy scene, not for the
   frame line the lead quoted.
5. d9978's resolution lever and the HW_RT diagnostics: with item 4. The lever
   is measured, not proven (phase-B 0.53 against 0.5625 pixels), and run 5's
   cheap-state lesson leaves the state as the confound. `LVINUX_HW_RT=0` is
   the software-traversal reference and `LVINUX_HW_RT_WHY=1` prints
   `HWRT-SKIP`/lift lines (`crates/lvinux-shader/src/emit/lower.rs:31`,
   `rayquery.rs:1-14, 46-49, 730-760`).
6. The direct-dispatch block: deprioritised. Run 4's 160-170 ms over ~3,100
   calls against run 3's 60-84 ms over ~2,600 was the heavy scene; run 7's
   light window spreads 2,575-3,165 dispatches over 20.9-29.3 ms and no
   pipeline in it exceeds ~10 ms.

#### The copy-back path: what the frame line counts, and the first overlap

Run 7's frame line at 09:28:45 reads `10.1 fps, 99.1 ms/frame (58.7
preparing: copies 27.8 ms 77.1 MB, textures 1.5 ms 16.0 MB; 5.4 on the GPU;
56.6 copying back)`. Two readings in it needed correcting before the ranking
above could be set.

- `5.4 on the GPU` is `SUBMISSION_US[1]` (`host.rs:16456-16459`), the
  submitting thread's own wait; with relay on the card wait sits on the relay
  thread, so the field collapses to almost nothing and says nothing about the
  GPU. The card-time meter in the same frames (09:27:42-09:30:26) reads
  **73.9-86.1 ms `in lists`** - ~80% of the frame - so the light scene sits
  near the GPU floor with ~15-20 ms of headroom, not GPU-idle.
- `56.6 copying back` is `COPY_BACK[0]` (`host.rs:16464-16466`); the relay
  line says the frame-line value is the relay thread's landing time
  (`host.rs:7525-7528`), and the numbers agree (53.2-55.5 ms landing in the
  three reports around it). Its split at 09:28:44: 19.2 flights landed in 12.7
  landings; 48.7 ms waited for the card with nothing to land, 16.0 ms for
  fetches of card copies' pieces, 53.2 ms landing in all. So ~49 of the 56.6
  is the thread waiting for flights - it overlaps the submitting thread's
  58.7 - and the landing work is 53.2 ms: 16.0 fetch waits + 30.2 merging
  (90.4 ms across the land threads, 380 jobs) + ~7 read-backs and ordering.
  (The line's `(LVINUX_RELAY=1)` is hard-coded; run 7 ran `LVINUX_RELAY=2`,
  and its switch set already has `LVINUX_RELAY_COPY=1`, so fetches were on
  the high-priority copy queue.)

The fetch and the merge are serial on the same thread. `relay_card_back`
records the pieces, executes on the copy queue and blocks in `wait_for_fetch`
(`host.rs:9356-9417`: the clock at :9356, the wait at :9363-9370, the execute
at :9384-9393, the wait counted into `RELAY_STATS[3]` at :9416); the merge
follows at once, and `land::each` runs on the pool threads *and the caller*
and returns only when every job has finished (`host.rs:9425-9474`;
`crates/lvinux-gpu/src/land.rs:299-349`, caller loop :318-326, join
:340-342). Only the PC-memory look overlaps the fetch today, through the
`meanwhile` callback (`host.rs:9547-9552`).

The first overlap to try: keep one fetch in flight. When a batch of flights
settles, record and issue its fetch (Execute + Signal + `SetEventOnCompletion`,
no wait), then merge the batch whose bytes are already in, and wait for the
new fetch only after that merge - its event has had the whole merge to fire.
The 16.0 ms of fetch waits then hide under the 30.2 ms merge instead of adding
to it, and the batch already merged is published (read-backs, writes, signals,
`host.rs:9573-9607`) after the wait, which costs nothing because the event has
already been set. It needs a second fetch buffer (`RelayFetch` has one,
`host.rs:9017-9039`, sized at :9320) and no ordering change: a fetch may move
earlier because `Shadow::card_merge_relay` excludes bytes sent after the
flight it ran behind (`host.rs:5111-5114`, `after` at :9400/:9409), and
`QUEUE_ORDER` documents that invariant (`host.rs:5129-5135`). Expected: up to
16.0 of the 53.2 ms, the light frame from 99.1 to ~83 ms (10.1 -> ~12 fps) -
the whole of the light scene's headroom, since the GPU floor there is 73.9-86.1
ms. Next after it, and bigger, is the refresh sweep in item 2 above.

Caveat on these numbers. Run 4 shared the box with another project (8x
`gen_parity_cases.py` and a cargo build; the lead sampled load ~19-27 on 16
cores, `/proc/loadavg` read 10.99/13.55/16.83 at my read), so the CPU-side
parts - preparing, copying back, relay waits, and the frame times themselves -
are inflated and are upper bounds. The card-time lines are GPU timestamps and
are the comparison to trust. The two runs also differ in DLSS mode and five
switches, so no run-4 number is a clean A/B against run 3, and run 6 is a new
binary (`4a8d8494`) besides; that is what the arms above are for.

### Run 5: paired-lanes A/B (08:07:44Z, `run-game-d.sh`) - inconclusive, misattributed

Same arm as run 4 plus `LVINUX_PAIRED_FOR=d9978c76,c519f7a7` (the paired
wave64-on-32-lanes lowering, `emit/mod.rs:773`). Its samples showed
`d9978c76c746d809` at 3.9-4.5 ms, which looked like a 28x speedup over run 4's
121.7 ms - but that reading was wrong. Parsing both containers' FSSM records
(payload-relative CS record at 0xb0, flags at +0x14, validated against the
code offset/size) shows **both programs are wave32** (`flags=0x80020` for
c519, `0x70020` for d9978): bit 5 set, so the paired branch never ran on
either, and its fingerprint change only forced a retranslation. d9978's 4 ms
samples are the program's own cheap state - run 4's 82 samples already span
3.89-140.68 ms around a 123.72 median - so run 5's samples landed in the
cheap state, not a fixed one. Run 5's noisy window picture (two screenshots
70 s apart, no fence detail) therefore has no confirmed cause yet; a clean A/B
against the same build is needed before it is called a bug. `c519f7a7` was
7.5-112.9 ms there, `3cf39f4495b908d0` 2.0-46 ms; frames 272-303 ms.

Lesson recorded rather than rationalised: a per-dispatch time is only a
speedup when the workload state matches; sample the distribution, not one
line.

### Run 6: rebuilt runner, first measurements (08:24:00Z, `run-game-e.sh`)

The runner built from the tree at 11:14 local (`4a8d8494...`, was
`8ddd669a...` at `72f31f2f`) - the old binary is kept as
`lvinux-runwave-72f31f2f.exe`. This is the first run with the new play
defaults (`LVINUX_SAMPLED_MARKS=0`, no `LVINUX_LEAVE_OUT`) and the SandBar/
prepare-grace/first-pass changes. Preload retranslated the shader book
(~200 s at the new fingerprint), title started 08:33:39, account picker at
08:34, prologue from 08:35.

Steady prologue so far (08:42): `3.1 fps, 318.4 ms/frame (53.6 preparing:
copies 18.9 ms 50.5 MB, textures 1.0 ms 12.0 MB; 211.6 on the GPU; 56.5
copying back 42.8 MB)` - against run 4's 463-473 ms and 355 ms GPU. Dispose
of that difference carefully: in these samples `d9978` is in its cheap state
(4.24-4.37 ms), so the frame is cheaper because the raymarch reconstruct has
little to do, not because the build fixed anything. `c519f7a7`
(CS_IrradianceCache_GatherCopy) is the same as ever: 11 samples, min 32.46,
max 147.08, median 103.87 ms. The heavy d9978 state (run 4: median 123.72)
had not arrived by 08:45; the run continues and is being watched for it.

Both hot hashes named from `cache/pipelines/known-shaders.bin` (seek-parse:
stage, 32-byte hash, u32 length, container): `d9978c76c746d809` is
`CS_ReconstructRaymarchClassifiedFull_2d384eab` (compute, 14,532 B) and
`c519f7a7946e3702` is `CS_IrradianceCache_GatherCopy_52377859` (compute, 2,616
B). A 2.6 KB gather-copy program at a 105.0 ms median (83 samples, min 3.4,
max 179.9) is the second target; its cost is work per dispatch, not shader
size.

**The heavy state arrived at 08:55:35, and from then on both hot dispatches
are heavy in the same frame.** Card-time lines (one timed frame in 60, both
hashes are single-call indirect dispatches, so each line reads as one
program's cost for that frame):

| window | c519 (ms) | d9978 (ms) |
|---|---|---|
| 08:46:47-08:55:10 (25 lines) | 37.94-121.52, median ~95 | 4.19-4.80, tight |
| 08:55:35-09:03:08 (16 lines) | 51.63-135.59, median ~107 | 106.33-118.33, median ~110 |

So nothing alternates and no cheap state is being traded: in the second
window the pair is ~200-250 ms of a frame whose whole GPU time is 260.1 ms
(09:02 line: `3.0 fps, 333.1 ms/frame (44.5 preparing ... 260.1 on the GPU;
42.1 copying back)`, 3575 draws), and the by-kind line at 09:01:29 reads
`389.4 ms in lists; indirect dispatches 242.14 (962), dispatches 111.16
(2915), end of a dispatch 13.07, indirect draws 10.79 (3901)`. Run 5's
paired-lane premise (one program hot) was wrong on the data, not just on the
wave size.

The 08:55:35 switch has no first-bind line (the last was
`fe71a5c67edd3d84` at 08:52:13), and the same window view was on screen for
minutes either side, so it is not a scene cut. Run 4 shows the same shape
(cheap for the first six minutes of the scene, then 124-132), so d9978's
state looks progressive in time within a scene - consistent with a cache or
budget accumulation crossing a threshold, which is the selector work item
below. Note the frame only moved 318.4 (08:42, d9978 cheap) -> 333.1 ms
(09:02, both heavy) while d9978 itself added ~106 ms; the rest of the GPU
work fell by about as much across the same interval (different scene, not an
A/B), so treat the pair's share of the frame, not the frame delta, as the
finding.

### Run 7: VRAM_BUDGET_MB=9500, the H2 A/B (09:17:45Z, `run-game-f.sh`)

Single variable against run 6: same binary (`4a8d8494`), same arm, same
DLSS/FG, only `LVINUX_VRAM_BUDGET_MB` 4500 -> 9500. The account picker took
the held Space as before, and the prologue came up at 09:20 on the new
budget.

**c519 is gone from every card-time top-16 line** (its threshold is ~2.5 ms
there), where run 6 had it at 37.94-135.59 ms. d9978 sits in its cheap state
(3.76-4.91 ms). By kind: `68.8 ms in lists` and `100.4 ms in lists` in the
two sampled frames, against run 6's 388.6-433.7. The frame line reads
116.2 ms/frame at 8.6 fps, and the cutscene is a new shot (the canteen
close-up, 1403 draws, letterboxed, clean picture) - run 6 held one yard shot
for 40 minutes and never advanced.

The pool lines, for the record: `the card's own 8862 MB in use of a budget
of 8875 MB` and the room line still says `no room, new textures wait` at the
last sample, so the queue is still full - but at a budget it can hold, where
run 6 sat at 7755 MB in a 4500 MB budget and refused 2,067 first uploads.
The observed 8875 MB is what the log says; it is not the 9500 setting. The
explanation is `host.rs:18210`: the budget is
`min(driver budget, LVINUX_VRAM_BUDGET_MB)`, so run 7's 9500 is above the
driver's 8875 MB and the setting is effectively off (use the driver's whole
budget), while run 6's 4500 was a hard cap well under what the scene wants.

Caveat: the scene is not run 6's (1403 draws against 3575-7174), so this
confirms H2 loudly but not scene-matched. The decisive repetition is the
yard scene when the prologue reaches it again; c519 is the line to watch
there. If it stays absent, H2 is settled and the playable arm's budget is
the first thing to change.

**Scene-matched confirmation at 09:29-09:30, on run 6's own yard-window
shot (5382 draws, within run 6's 3575-7174 range).** c519 has zero card-time
samples in the whole run (4 mentions total, all binds/first-use lines), the
by-kind line reads `75.1-80.3 ms in lists` against run 6's `388.6-433.7`,
and the frame is 9.4-10.1 fps at 99-107 ms. H2 is settled: with the budget
cap off, the title stops re-gathering its irradiance cache every frame, and
the playable arm must not set `LVINUX_VRAM_BUDGET_MB` low.

**The mechanism behind H2 is our own window policy, and c519's code is
confirmed innocent (a-mandy, static + logs).** The 4,500 MB cap did two
things: it starved the texture pool (run 6's `no room, new textures wait`,
2,067 refused uploads) and it zeroed the title's card windows -
`shadow.rs:768` `default_window_card_mb` returns 0 below an 8 GiB budget and
9% (<=1024 MiB) from 8 GiB. The logs agree: runs 4/6 print `card room for
windows window_card_mb=0`, runs 3 and 7 (both 9,500) printed 855. Without windows,
`shadow.rs:725` says "every draw that takes vertices, indices or constants
from the title's own allocator reads them over the bus" (the 4070 SUPER note
there: 3 -> 21-25 fps from windows alone). c519 is a straight-line stream of
exactly that memory: native-only CS, 1,088 B, wave32 64x1x1, 187
instructions, 0 backward branches, 0 LDS/GDS, 0 atomics, no append, one
workgroup per title-built (dst, src) pair copying a 10x10 page, ~9,096 B per
group. At the card's 672 GB/s 104 ms would need ~70 GB (a 22k-square cache -
no); at the bus's 25-50 GB/s it needs 2.6-5.2 GB, a 5.3-7.5k-square cache -
yes, which is why the number is steady and scene-independent in that regime.
Our DXIL is 1:1 (74 `dx.op` calls, 21 blocks, no loops); the only atomic in
the dump is our `LVINUX_SAMPLED_MARKS` mark (`lower.rs:9025-9095`), which
was ON in the fast run 3 and OFF in the slow run 6. `NARROW_BARRIERS=groups`
is ruled out by its own stats (3.0 skipped + 1.0 narrowed + 0.0 global per
frame), and `SWEEP_AHEAD`/`LATE_WAIT_LISTS` equal the code defaults
(`host.rs:5045`, `:5378`). H1 retains one caveat: the indirect path stamps
`INDIRECT_DISPATCH` before `ExecuteIndirect` without a `DISPATCH_END` (only
direct `Dispatch` has one, `draw.rs:5130`), so the interval absorbs unstamped
barriers - but the barrier stats leave no 100 ms there. So do not change
c519's codegen; the settings lever is `LVINUX_VRAM_BUDGET_MB` (unset, or at
least >= 8 GiB so windows exist), and if a low budget must be tested
intentionally, `LVINUX_CARD_WINDOWS_MB` (override read at `shadow.rs:740`)
separates the two effects: 4,500 + 855 restores windows while the pool stays
starved. d9978 is the opposite shape - 3,155 instructions, 7 real backward
branches, 123 memory ops (40 `image_gather4_lz`, 31 `image_sample_lz`, 16
`image_load`, 20 `ds_*` LDS) - scene- and state-dependent, and still the GPU
target.

**And the bottleneck has flipped while we watched.** On the same frames the
frame line reads `58.7 preparing: copies 27.8 ms 77.1 MB, textures 1.5 ms
16.0 MB; 5.4 on the GPU; 56.6 copying back` - the frame is CPU-bound on our
submission path (preparing 53-74 ms and the relay thread's 51-81 ms copy
back, which overlap). Do not read the `5.4` as GPU load: it is
`SUBMISSION_US[1]`, the submitting thread's own wait, and with relay on the
card wait sits on the relay thread; the card-time meter over the same frames
reads 73.9-86.1 ms `in lists` inside a 99.1 ms frame, so the light scene is
~80% GPU-busy with only ~15-20 ms of headroom (a-sync's correction, and the
subsection at :3548 with the full split of `copying back`). The room line
still says `no room, new textures wait` at 8802 MB of an 8822 MB driver
budget, so a full queue is normal; what was pathological was the 4500 MB
cap. Next target is the copy-back/prepare overlap: a-relay is implementing
the one-fetch-in-flight overlap, whose ceiling is ~83 ms / ~12 fps in this
scene, after which the submit thread's refresh sweep is the next cut.

**d9978 flipped to its heavy state again at 09:34:47, ~10-13 min into the
scene** (115.87, then 104-117 ms; c519 never appears anywhere in the run).
The stats block one line before the flip (09:34:35) reads: `frame times ...
median 252.5 ms`, `the card's clock per frame: nothing of ours queued 2.8 ms
(the card about 99% busy by this count)`, `cardmeter: 196.3 ms in the
title's 219 lists`, `preparing per frame ... 87.0 ms`, `the sending thread's
part ... 60.2 ms recording what goes up to copies`, `title bytes put in
under flights' shader writes ... 73166 changed runs, 9.21 MB`, and
`list calls translated by threads of ours per frame (LVINUX_THIN): 50822 in
409.2 ms (all threads)`. No first bind accompanies the flip in any run.

Reading across runs 4, 6 and 7, the cheap state appears to be the
still-streaming world and the heavy state the loaded one: the flip comes
minutes into the scene, once, with no pipeline change, and run 6 (4500 MB
cap, pool refusing uploads) never reached it in 40 minutes while runs 4/7
did. That makes d9978-heavy the normal gameplay cost, not a pathology, and
c519-at-4500 the loading pathology. To be confirmed when the prologue
reaches player control: the heavy state should persist from here on.

**What the heavy frame is made of above d9978 (log, 09:35:00-09:35:22).**
Both sampled top-16 lines put d9978 first at 107.04/107.78 ms, then
`982f3cccd5c04294` 10.52/11.85 ms (1 indirect call; not in the light
window's top-16, below its ~0.7 ms cut), `14264103296aa43a` 5.53/5.98
(2 calls), `512416d975ace48b` 5.91/5.36 (480 calls), and ~10 ms of tail.
The top-16 sums to 143.6/147.1 ms inside the 188-206 ms frame; the light
window's top-16 sums to 33.9/38.6 ms inside 99 ms (its biggest single
entry is 10.92 ms, so the light floor is a long tail, not one pass).
Cutting d9978 back to its light-state 4 ms would therefore leave a
~85-100 ms GPU floor with no dominant pass - the floor is structural.
The phases then part company: in the heavy window the card clock reads
99-100% busy with 0.0-2.5 ms "nothing of ours queued" (0.0-0.1 ms of it
behind the submitting thread), so CPU cuts cannot move a heavy frame at
all; the CPU path ranks first only for the light/streaming window, where
the card idles 1.3-32.5 ms behind the submit thread (76-99% busy).
Identifying `982f3` (heavy-only) and `512416` (480 calls) is a-mandy's
current static task.

### Run 8 plan (static, pending the box)

Nothing here runs until the user says so. The old `run-game-g.sh` was in
`/home/sanjxz/vic-static`, which no longer exists; rebuild it from run 7's
recorded command line (the first lines of
`.../lvinux/logs/lvinux-nvidia-play-20261202-091745-360.log`, preserved in
`/home/sanjxz/vic-static/logs/`) and differ from run 7 by one line:
`LVINUX_VRAM_BUDGET_MB` removed (the cap was the pathology; unset leaves the
driver's budget, `host.rs:18210`, and keeps the 855 MB card windows,
`shadow.rs:768`).

Purpose, in order:
1. Baseline, single-variable against run 7: does removing the cap (rather
   than setting 9,500, which was already effectively off) reproduce run 7 -
   `window_card_mb=855`, zero c519 card-time samples, d9978 3.8-4.9 ms in
   the light window then its one-way heavy step - and does the prologue
   reach player control? Run to control or 45 min, whichever comes first.
2. If control is reached and heavy is steady: the FORCE_LOOP A/B on d9978
   (zero code, R1d): `VKD3D_SHADER_QUIRKS="c30b5d2a2e27d37a FORCE_LOOP"`,
   verify with `VKD3D_DEBUG=info` ("Adding shader quirks"). Same binary,
   one variable.
3. The R1a float-form A/B (runbook at :219) once the offline emit probe
   shows the tiers move d9978's DXIL by more than the 5% falsifier: ABBA with
   warm-ups, `LVINUX_HOST_RDNA=1 LVINUX_RDNA_FLOAT=15` against 0, same
   binary, fresh cache outside the repo, heavy-state windows matched.
4. Then, only with a rebuilt translator, `LVINUX_GATHER_ORDER=1`
   (a-shader-rt's gather-order pass) as its own run.
4. Instrumentation to carry if merged by then: d9978's indirect group
   counts (a-shader-rt's change list) and the present split (a-relay's
   `LVINUX_PRESENT_SPLIT=1`). Additive and rate-limited, not variables.

Read off each run: d9978's card time and its state step, c519 card-time
lines (must stay absent), by-kind totals, the card clock's "nothing of
ours queued" and "idle behind us", THIN calls, preparing/copy-back, frame
fps, the pool/window lines, and whether the frame is card-bound (idle ~0)
or behind the submit thread (idle > 5 ms). Failure signals: c519 returns
(the cap is being applied somewhere); no heavy step by 45 min (the input
population is scene/clock dependent, so the group-count line is the
decider); anyone quoting `5.4 on the GPU` as GPU load (it is the submit
thread's wait - use the card clock).
