# Tricks and sources

A record of the performance, memory and ray-tracing mechanisms in this tree that
came from another project: what each does, the commit and file it was taken
from, and where it stands here. The list was checked against the source — the
switch, the function, its tests — not against the research reports alone. A
mechanism that was read and measured elsewhere but is not in this tree is under
[Sourced, not taken](#sourced-not-taken), with the reason.

`wave tree` is the December 2026 work as it stood uncommitted at `697ab0a1`
(now committed in `9e506832`); `HEAD` is committed at or before that commit;
`base` came with foxhound on 2026-11-26. In `From`, the commit is the source's;
the file is the source's
where the report records it, and this tree's where the port kept only the
commit. Short names are the forks as the reports and the tree's own comments
name them. A row is performance or memory work unless tagged: **fidelity**
changes what is drawn, and **perf+fidelity** marks one that does both.

## Shader translator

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

## Host and submission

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
| `LVINUX_COMPILE_DEDUP` | One host pipeline build per pipeline key, shared by every creation of it: the title describes 84,000 and draws with some 2,000, and each duplicate compile took a worker from the pipelines the first frames wanted (441 duplicate starts over a 22,882-pipeline world load in the source, 4 after) | bogdy (`origin/engine/v1` `crates/bogdy-gpu/src/pipeline/make.rs:2255-2274`, larp #4434) | on; `=0` one each | wave tree |
| `LVINUX_QUAD_PREWARM` | Makes the quad mask variant of every depth-tested triangle pipeline made while the early book is open, ahead of its first masked draw; made on first use a variant compiled in world 3 to 6 s each and the object popped in instead of fading (larp PR #970) | bogdy `crates/bogdy-gpu/src/pipeline/host.rs:161` | off; `=1` | wave tree |
| `LVINUX_KEEP_WORLD_PSOS` | Keeps the load's host pipelines for the run, so the world's frames do not make them again at their draws once the title releases and recreates them (the fork's `Pending::world`) | bogdy `crates/bogdy-gpu/src/pipeline/make.rs:1690`, larp PR #967 | off; `=1` | wave tree |
| `LVINUX_DRIVER_CACHE_TRIM`, `LVINUX_DRIVER_CACHE_PATH`, `LVINUX_DRIVER_CACHE_PRESSURE_MB` | Trims the driver's mapped shader-cache views (`\nvidia\dxcache\*.nvph`) out of the working set by an address-space walk and `VirtualUnlock` (which fails `ERROR_NOT_LOCKED` and takes the pages out); while free RAM is under the pressure line every mapped view is re-trimmed at each look, and `residency::refresh` wakes the worker on the rising edge | vodka fork (`crates/larp-gpu/src/drivercache.rs`, GPL-3.0); the once-a-minute pressure worker, 3072 MiB default and immediate wake from MiniXS (`crates/larp-gpu/src/drivercache.rs:1-25,83-129`, GPL-3.0-or-later; its header: "Ported from DropItLikeItsHot") | `TRIM` off; `=1`; window `=0` never | wave tree |
| `lvinux nv-profile` (a command, not a switch) | Writes the driver's own profile `LVInux (shader heap)` with DWORD `0x001ABC0F` = heap bytes (1024/2048 MiB), so a ray-traced session's pipeline count does not exhaust the 512 MiB default (device lost `0x887A0005`); reached through `nvapi64.dll` at run time, no import library added | Darner's `nvprofile.rs` (GPL-3.0-or-later) as MiniXS, bogdy and larp-city carry it | `--heap`, `--check`, `--remove`; `LVINUX_NV_PROFILE_CHECK=1` | wave tree |
| `LVINUX_DSTORAGE_PREFETCH_MB`, `_RECORD`, `_MIN_FREE_MB` | Warms Windows' standby list with the ranges a recorded run read, in time order, so the title's reads come out of RAM: lowest thread priority, low I/O hint, 4 MiB blocks, gaps up to 256 KiB read through, a free-RAM floor, and a 5 s text list writer (`lvinux-prefetch 2`) | Gimmzy fork (`crates/larp-hle/src/modules/dstorage/prefetch.rs`) | off; `MB` opt-in | wave tree |
| `LVINUX_APU_POOL`, `LVINUX_APU_THREADS` | Opus decoding on a worker pool beside the title's CPU, one stream's commands at a time in FIFO order, results dequeued in queue order (a pending result returns `PENDING_RESULTS`); `=0` decodes when queued, and a pool that cannot start falls back to that | MiniXS (`crates/larp-hle/src/modules/apu.rs:10-16,233-246`), which cites MiniVI Wave 8B (`1193611`) / ReTerryDavis/ReVIctory PR #37 (`073fc17`, GPL-3.0-or-later) | on; `=0` off | wave tree |

## Memory and VRAM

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
| `LVINUX_MAX_TEX_DIM` | **perf+fidelity.** Raises a streamed copy's first level until both sides fit under the cap, so the copy reads and holds fewer mips: a 4096x4096 chain under 2048 begins at level 1, under 1024 at level 2; the governor's stage cap can only tighten it | MiniXS (`crates/larp-gpu/src/mips.rs`, the streamed mip ceiling; GPL-3.0-or-later) | off; a px cap | wave tree |
| `LVINUX_CARD_GOVERNOR` | **perf+fidelity.** Four stages mapping to a dimension cap and a texture-detail drop, stepped by the host's DXGI budget/use with hysteresis (up after 2 s over budget or 5 s over the target; down after 15 s well under); off means the system is asked nothing | MiniXS (`crates/larp-gpu/src/cardmem.rs`, the stage table and hysteresis; commit `8a58d63b2cd66435ad793b5ccfa008dedda8e1a0`; GPL-3.0-or-later) | off; `=1` | wave tree |

## Ray tracing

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
| `LVINUX_AS_DEMOTE`, `LVINUX_AS_DEMOTE_FRAMES` | An updatable bottom level the title has stopped using is built again in full without `ALLOW_UPDATE`, so the buffer's update reservation is not carried; exact because it is issued only when the reuse key of the last submitted build still describes every input range at the same shadow revision (the fork measured 1,695 MB -> 455 MB on an RX 9070 XT) | VIctory-xmem `HWRT DEMOTE` (`crates/victory-gpu/src/hwrt.rs:1617-1637`, `docs/HWRT.md:30`; Tim van Oudheusden `0540cc2`) | on; `=0` off; 300 frames | wave tree |
| `LVINUX_AS_IDLE_SECS` | Spare build memory (`LeasePool`) nobody takes is let go as the next piece is given back, besides the cap and the card-budget trim | VIctory-xmem (`crates/victory-gpu/src/hwrt.rs:1273,1348-1379`, `LEASE_IDLE_MS`) | 10 s; `0` never | wave tree |
| `LVINUX_AS_SIZE_BATCH` | Adjacent postbuild-info queries of one type and output size go in a single `EmitRaytracingAccelerationStructurePostbuildInfo` call, up to 32, then copy to their own structures under one barrier pair (D3D12 defines the batched output as a contiguous array) | VIctory-xmem (`crates/victory-gpu/src/hwrt.rs:4062-4098`, `VICTORY_HW_RT_WAVE_SIZES`; Tommie Hansen PR #913) | on; `=0` off | wave tree |
| `LVINUX_RAY_TRACING`, `LVINUX_RT_SHADOWS` | **perf+fidelity.** The settings detour writes the title's `rt_*` fields: `off` turns every ray-traced switch to 0, `reduced` every `rt_*_shadows`, `full` leaves the block alone (a field already 0 is not rewritten); the shadow floor raises `rt_directional_shadows` to Medium and yields to the mode | Gimmzy (`crates/larp-hle/src/settings.rs:914-950`, F10 `ray_tracing`; floor `:933-950`) | mode `full`; shadows off | wave tree |

The `LVINUX_BVH_SIZE_COPY` copy itself stays off. The fork's apparent
default-on is gated on its builder (`VICTORY_BVH_BUILDER=1`); with the answer
on (`LVINUX_BVH_SIZE_ANSWER`, the default with our builder) the compacted
sizes are written to the title slot before submission, so the copy is
unnecessary outside the diagnostic `LVINUX_BVH_BUILDER=1
LVINUX_BVH_SIZE_ANSWER=0`.

## Fidelity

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
| `LVINUX_MIP_BIAS` | **perf+fidelity.** A sampler LOD offset on the title's console sampler descriptions: `auto` applies `NativeBias + log2(render/display width) - 1.0` while an upscaler is active (-1.585 at 2/3, -2.0 at 1/2), or a float; sums with the title's bias and clamps to D3D12's range, keeping comparison, reduction and point samplers as the title made them | vodka (`crates/larp-gpu/src/mip_bias.rs`, GPL-3.0-or-later) and bogdy (`crates/bogdy-gpu/src/mip_bias.rs`, GPL-3.0); the formula follows NVIDIA's DLSS Programming Guide 3.5 | off; `auto` or a float | wave tree |
| DLSS Ray Reconstruction | **perf+fidelity.** Replaces DLSS Super Resolution at the FidelityFX upscaling hook wherever the title's G-buffer guides, the camera and the decoded guides are all there; decodes the title's albedo, octahedral normal and smoothness encodings into the linear guides; falls back to Super Resolution on a frame without guides or on an LDR scene | NVIDIA Streamline (`sl.dlss_d.dll`); the G-buffer watch and guide decode are this fork's (`lvinux-gpu/src/rr/`) | off; `LVINUX_RR=1`; `LVINUX_RR_PRESET`; probe `LVINUX_RR_PROBE=1` | wave tree |
| `LVINUX_NO_AIM_VIGNETTE`, `LVINUX_NO_LENS_FLARE` | **fidelity.** Turns the aim/fast-move vignette's guard `jne`s into `jmp`s, and replaces the lens-flare call with a shim that then finds `PhotoMode_LensFlaresMin` | ZiZc3's VI-Patch as Darner ports it (`darner-loader`'s `vi_patch`, GPL-3.0) | off; `=1` each | wave tree |
| `LVINUX_FIRST_PERSON` | **fidelity.** Holds the title's camera selector at its first-person mode from the selector's entry (view mode kept at 2), putting the value found there back when switched off; a short black cut as when the title changes view | Gimmzy fork (`crates/larp-hle/src/firstperson.rs`, `b99f876b…`) | off; `=1` | wave tree |
| `LVINUX_WEATHER_FIX` | **fidelity.** Dynamic weather progression and seasonal schedule fixes: one three-byte code patch (`mov r8b, 1` -> `mov r8b, bl`, honouring `bPersist=0` on an overtime transition) and ten function-entry detours, all-or-nothing over eleven pinned sites | sov87's larp-weather-fix (commit `4a675df`, GPL-3.0-or-later) as the Gimmzy fork carries it (`apps/larp/src/weather.rs`) | off; site check only here — this loader lacks the trampoline/xmm/return primitives, so nothing is placed | wave tree |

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

## Sourced, not taken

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
  replacement is not for now, and the pack is policy-forbidden besides.- **Subrender** (fxceless/victory-fork's work-alike command-stream port): the
  audit found the fork's async compute patched off, and the subsystem is ~2,990
  lines behind a byte-identical build check (relocate 427, replay 421, detour
  514, after 208, plus iced-x86); staged as a report-only relocation pass first,
  then six recorder threads behind a default-off switch. Deferred to the next
  wave.

The gather-order and quartet reorder (`LVINUX_QUARTET_REORDER`,
`LVINUX_GATHER_ORDER`) are this fork's own analysis of d9978, not a pull.
`LVINUX_CARD_TIME` is this fork's own instrumentation; no external source for
it is recorded.
