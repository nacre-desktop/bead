# 0254 — Render and worker hot paths

Smallest-change fixes for audit items A3, A4, A5, B1, B2, C1-C4 on the worker and render side, in support of the interaction CPU goal in [0245](0245-interaction-cpu.md). Microbenchmarks below do not establish host-shell CPU; the live gate stays with the lead.

## Changes

- A3: worker packets carry `Arc<Scene>`; the UI thread unwraps the last holder instead of cloning. The host/session copies remain (their ownership crosses this unit's session boundary).
- A4: done in round 2 below.
- A5: each script retains one separate action VM. Every action evaluates fresh exports in a new sandbox environment; reset drops exports and module caches, restores the built-in `require`/`math.random`/`math.randomseed`, re-sandboxes and collects garbage twice. Errors, fallback imports and RNG calls discard the VM. The generation VM, 50-ms allowance and 8-MiB per-VM limit remain separate; resource reporting includes the retained action VM. Only changed store values are re-validated after an action.
- B0393/B0394: an action's stores come back through Luau, which has one number type, so they are compared as Luau numbers: a float equals the same whole integer, and integers (wide ones kept exact) compare exactly. An untouched store, Rust-owned (`bead.*`) or not, is neither a write nor rewritten. A failed action (session paths and `action_values`) is a refused input: `Session::reject` rolls back and keeps the current scene without the reload banner, and the worker still logs `UI_ERROR`. Reload and render failures keep the banner. A runtime update (not a reload) whose behaviour or markup budget overruns is treated the same way: no banner, no offset, still logged as `UI_ERROR` (B0464).
- B0566: an action converts a store to Luau only on its first read or write (generalized `for k, v in stores` converts them all) and decodes back only those, with the same create/remove and `bead.*` errors, so a `noop` no longer converts, decodes and compares every store both ways (A5 below: 221 µs on the 127-store bar, 915 µs on the panel).
- B1: borrow layer-owner names and ordinal keys during `TreeCache::prepare`; resource IDs and cache-key semantics are unchanged.
- B2: `SnapshotFingerprint` hashes borrowed primitives, layer/clip metadata and reveal substitutions; asset identity/content is compared without cloning the scene or building JSON.
- C1: a completion channel wakes the event loop when a snapshot job finishes, replacing the 2-ms polling timer; a premature channel close reports failure.
- C2: the bounded alignment table is retained between damage calculations (at most about 256 KiB per damage tracker instead of a per-frame allocation).
- B0564: `FrameDamage` hashes item keys, ids and its pairing map with fixed-seed foldhash instead of SipHash (keys stay process-local and deterministic), and a graph item whose key and style equal last frame's at the same index shares that frame's copy, so a pure offset move clones no graph (0 copies over 8 frames, was one per item per frame); damage rects are unchanged.
- B0570: `TreeCache` content, raster, layer and frame keys, `SnapshotFingerprint` and the reveal-art, SVG and image cache keys hash with B0564's fixed-seed foldhash instead of SipHash (keys stay process-local and deterministic; SipHash was 3.7 % of worker samples, mostly these keys, so about 2-3 % is expected), and a slide frame hashes its content key once, kept until the next prepare for the same scene, frame, scale and format, instead of once per damage rect (2 rects: 1 key, was 2); pixels are unchanged.
- B0574: an unchanged `TreeCache::prepare` makes no `(id, scale)` cache key and no layer id list (only an insert makes a key): a raster item's lookup moves its item's id into the key and back, a retained node's refills one kept key, and a layer's content key hashes its primitives' ids directly (the same bytes a `Vec<&str>` hashes), so of the about 1900 allocations of an unchanged panel prepare (B1) each raster item drops one and each layer two (`an_unchanged_prepare_makes_no_cache_keys`: 0 keys, was 7 + 7 on a 7-layer scene with 7 rasters); keys and frames are unchanged.
- C3: raster validation is reused for the same immutable prepared frame; frames with mutable image payloads still validate.
- C4: `draw_current` borrows `scene.motion` instead of cloning it.

## Measurements

One oyster container job (ubuntu 24.04, 6 CPUs, rustc 1.99.0, release), the 0252 audit harness, median of 30 runs. Before = main at 01561c71, after = this branch on the same base. Fixtures: `bar` (41 primitives, 127 stores) and `panel` (302 primitives, 300 clips). A3, C1 and C4 time the old and new pattern side by side. Allocation counts are exact; times vary about 10% between runs (bar B2 before measured 36-47 µs across runs).

| Item | Case | Before µs / allocs | After µs / allocs |
|------|------|--------------------|-------------------|
| A3 | worker-to-UI scene handoff (2 clones vs 2 `Arc`), bar / panel | 8.5 / 326, 73.4 / 2516 | 0.0 / 0, 0.0 / 0 |
| A4 | `Mirror::read` per packet (deferred), bar / panel | 20.8 / 177, 177.8 / 1068 | 20.3 / 177, 177.9 / 1068 |
| A5 | `action_values("noop")`, bar / panel | 505.0 / 917, 1072.5 / 2873 | 221.5 / 855, 915.4 / 2801 |
| B1 | `TreeCache::prepare` unchanged scene, bar / panel | 48.1 / 546, 383.8 / 3720 | 38.1 / 302, 323.2 / 1900 |
| B1 | prepare after one text change (bar) / scroll step (panel) | 216.8 / 1177, 441.0 / 3817 | 200.9 / 951, 387.5 / 1997 |
| B2 | frozen-snapshot reuse check, bar / panel | 46.6 / 172, 287.4 / 1271 | 5.6 / 0, 73.2 / 0 |
| C1 | 10-ms snapshot job to completion | 12.06 ms / 18, 5 wakeups | 10.17 ms / 14, 1 wakeup |
| C2 | `FrameDamage` 200 rows, middle shifted | 214.4 / 11 | 112.0 / 10 |
| C3 | three `prepare_on_ui` on one frame, bar / panel | 1.0 / 0, 23.9 / 0 | 0.4 / 0, 23.7 / 0 |
| C4 | `scene.motion` per draw, bar / panel | 0.0 / 0, 0.0 / 1 | 0.0 / 0, 0.0 / 0 |

C3 gives no measurable gain on `panel`. Cost of A5: the retained action VM adds 412 KiB of Lua heap to the bar script after 100 actions (inside the 8-MiB per-VM limit).

## Checks

Full CI replica (fmt, clippy `-D warnings`, workspace tests, `bead check` on every example, boundary scripts, private-bus tests, cargo-deny) passed on oyster for the final branch. No public framework API changes; existing tests are unchanged. Added coverage: action isolation, limits and module reclamation, layer identity, reveal fingerprint invalidation, snapshot-worker termination. Raw harness and logs stay untracked in `.lead/`.

## Round 2 (B0260)

- A4: `SceneSource::state_revision` (default `None`) changes whenever `accessibility_tree`, `state_summary` or `saved_state` may. While it holds, the worker shares the last copies of those three in the next mirror; regions, deadlines and resource counts are still read for every packet. `Session::state_revision` covers a commit (scene, nodes, stores), a label change, any in-place store commit and a host's direct `stores` reconcile (the store count changes); staged transactions, pointer moves inside a control and empty updates keep it. Folder views report it; other sources read every packet until they opt in.
- B0391: an animation frame (an empty `Model`) whose source still asks for a wakeup also shares the copies, with the revision they were read at, so a running animation (every frame commits) reads them once and the frame that ends it, which has no wakeup, reads them anew even without a new revision. They may lag for at most the animation.
- B0562: a worker's mirror read builds the state summary only when a diagnostic can print it (verbose logging or `BEAD_PRIVATE_INPUT_PROOF`) and the resource line only under verbose logging, so a production read calls neither (before, `resource_counts` ran on all 1,084 reads of a 35 ms-mirror interaction trace and a summary-building host serialised every store per new revision); enabled reads are unchanged.
- B0571: a worker's mirror read builds the accessibility tree only while an assistive client is active (accesskit's activation and deactivation handlers set a process-wide flag), so a session without a screen reader builds none (before, about 2 % of worker CPU, 1.6 % of bead-worker samples in the perf-1222 profile); activation also sends the host one wakeup that gives each bar, the panel and the window an empty `Model`, whose read builds the tree although the revision is unchanged, and the first tree read that way reaches the bridge without a commit (accesskit stays pending until then), after which commits replace it as before.
- A3: feedback-only frames (scroll thumb fades) and graph frames keep the committed nodes instead of copying them, and the worker's Accepted packet no longer resends the scene its Ready packet delivered, so the UI thread copies a staged scene twice instead of three times. The host's pending copy stays: the session and the worker each need an owned scene (the worker adds prepared frames) and `SceneSource::stage` returns by value.
- B8: a full `TreeCache::prepare` records its frame hash before the trailing run of parentless one-fill layers (scroll thumbs). The next prepare whose earlier items, clips, ids, image keys and layers match the last frame reuses them and builds only that run; the frame, key included, equals a full prepare. Multi-scale bakes, non-dense image policies and scenes ending in other primitives take the full path.
- B4: computed store reads are visited by reference instead of collected into a `Vec<String>`; a computed cache entry takes its recorded reads instead of cloning them.

Same harness on oyster (3 alternating rounds, base 327d5399), µs / allocator calls. The A3 UI copy is one `Scene::clone` per transaction (bar 5.8 / 163, panel 41 / 1241), not timed end to end.

| Item | Case | Before | After |
|------|------|--------|-------|
| A4 | mirror read for a no-change packet, bar / panel | 20.5 / 177, 171.7 / 1068 | 0.4 / 1, 1.2 / 2 |
| A3 | scroll-thumb fade frame, session stage (panel) | 465 / 3062 | 248 / 1257 |
| B8 | fade frame `TreeCache::prepare` (panel) | 477 / 1906 | 202 / 919 |
| B8 | unchanged scene with a thumb / after a scroll step (panel) | 319 / 1900, 336 / 1900 | 103 / 913, 334 / 1901 |
| B4 | bound text change / hover / Luau animation frame (bar) | 94 / 966, 42 / 700, 1316 / 3213 | 91 / 896, 39 / 670, 1281 / 3153 |

Fade-frame samples follow a sleep to the frame deadline, so they run colder than the other cases. Added coverage: the state revision holds exactly while the tree and summary cannot change; settled packets share copies until the revision changes; feedback frames keep the committed nodes; Accepted reuses the Ready candidate; thumb-only frames equal a full prepare across appear, fade, vanish and content changes.


## Busy worker attribution (B0296)

- Each worker thread accounts the thread CPU of every job (`thread_cpu_ns` around the job, from the job's receipt to the next loop turn) in two windows that open at its first job: 30 s at 25% (stretches) and 600 s at 1% (the steady idle tick, at most 6 lines an hour). When a job arrives after a window has run its length and the window's CPU is at least its share of the wall time, the worker prints one stderr line and starts a new window; a quiet worker prints nothing, and idle gaps are never reported on their own.
- `WORKER_BUSY session=<label> window_s=30 cpu_pct=<n> jobs=<n> top=<kind>:<count>:<cpu_ms>,... animation_packets=<n> bake_ms=<n> rasters=<n> session_ms=<n> luau_ms=<n> layout_ms=<n> mirror_ms=<n> cpu_preps=<n> top_phases=<kind>:<luau_ms>/<layout_ms>,... top_key=<store key>:<count>`: `top_key` is the most named key of the window's `Model` updates (keys only, absent without any); `bake_ms` is the thread CPU spent in `bake` and `rasters` the cache builds it made (B0384), so a live line splits bake from stage and shows whether bakes are warm; `session_ms` (Session::new / Generation::load, including the panel factory, which runs before the first job and lands in the first window), `luau_ms` (markup), `layout_ms` (patch or ViewIR plus layout) and `mirror_ms` (`Mirror::read`) are thread CPU from `profile::Phase` guards (B0388), and `cpu_preps` counts the `PrepareCpu` jobs run, including those hidden in the Ack wait and the queue flush (B0388; near the Model stage count means a CPU presenter stuck in snapshot mode). `top_phases` splits the same top kinds' CPU into their luau and layout phase time, so a costly kind shows whether markup or layout dominates (B0402). Diagnostic arms only: `BEAD_WORKER_BUSY_MIN_PCT=<pct>` replaces every window's threshold (invalid is ignored); `top` is the three costliest kinds. A kind is the `Job` variant; `Stage` and `ContentScroll` add the `UiEvent` variant, through `Output/Panel/Window/Overlay/Canvas` wrappers (`Stage/Output/StoreChanged`). Names come from a `Debug` writer that stops at the first non-identifier character, so no payload is formatted. The line goes out in one write(2), as do `PANEL_SLIDE` and `PANEL_OPEN_LATENCY` (`profile::eline`), so a stdout line sharing the log cannot land inside it (B0411).
- `PANEL_SLIDE` ends with ` main_builds=<n>` (B0388; B0408 appends ` gap_dispatch_ms=` after it): the rasters the main-thread presenter's cache built over the slide (after ` slide=none` when present); any main-thread raster on a companion panel shows live (overlay slides report 0). The SVG process cache (8 MiB) is charged as `svg-pixmaps` in `cache::report()`.
- The label is `primary:<output>` for the bar session, otherwise `panel`, `window`, `overlay` or `canvas`. `animation_packets` counts empty `Model` stages (the animation frame signal).

## Worker queue backpressure (B0332)

- Palettes: `WallpaperPalette` carries the full overlay (the session merges it over its base palette, not over the previous overlay), so a newer one removes any older one still queued and goes to the back. The replaced palettes ride on the newest one's packets (`Packet::wallpaper_palettes`, send order, newest last) and the host settles each of them just before the newest: a fence or tween sees the same acknowledgements as without coalescing, only later, never before the newest palette is staged. Each removed job releases its pending credit. `Output(epoch, id, WallpaperPalette)` never reaches a queue: the app unwraps it into that output session's own worker.
- Key repeats: own (`key_repeat`) and system repeats reach the source through `SceneSource::stage_repeat` (default: `stage`). A worker drops a repeat while an earlier one is still queued, so a held key waits behind at most one and nothing replays after release. Presses and other events are never dropped; only the key's own `Command`/`Key` event is a repeat.
- `WORKER_BUSY` ends with ` coalesced_palette=<n> dropped_repeats=<n>` when either is nonzero in the window.
- The worker's image policy follows the companion's renderer (B0336, correcting B0332): Dense while it paints on CPU, the configured policy while it paints on GL. `PrepareCpu` adopts the CPU snapshot's warm cache as it is (Dense), so the next bakes give the CPU presenter rasters it can paint; an empty cache resets with the configured policy. When the companion switches to GL (`cpu-to-gl`), `SceneSource::restore_image_policy` (default: nothing) has the worker restore its configured policy, in send order with `PrepareCpu`; from then on a `bake_size` image is one upload payload. Forcing `UploadOnly` at adoption (B0332) left a CPU companion with payloads it cannot paint, so it asked for `PrepareCpu` on every scene. A switch back to CPU needs no reverse: its next `PrepareCpu` adoption is Dense.
- A resource job (`PrepareImages`, `PrepareCpu`, `RestoreImagePolicy`) queued behind a stage runs, in send order, before that stage waits for its Ack (B0337). The host withholds the Ack while its upload waits for those resources and never resends a request still marked requested, so a queued job used to freeze the worker.

Parked (B0336 follow-up, 2026-12-02): on a host's first-ever open of a full-screen view, the first stage with content after `RENDER_POLICY ... transition=cpu-to-gl` still baked with the worker on Dense, because `RestoreImagePolicy` had not reached it yet. That one bake took 57.5 ms (builds=27). Two parts:
- an 8x256 `bake_size` ramp image was painted into a full-screen CPU layer (`layer_bake` 33 ms);
- tinted and clipped images were rastered at full rect size (~32 ms).

The bake fell inside the host's held entrance, so it delayed the release without visible jank, and reopens did not show it. Candidate fix: restore the configured policy with the cpu-to-gl transition, while keeping B0336's guarantee that the last CPU frames have paintable rasters. Reopen this if a cold reopen after an idle release, or another panel's first open, shows the same Dense stage.

## Fade stalls (B0387)

A mid-fade retarget bakes into an uninitialised GL texture (cleared on the GPU) instead of femtovg's zero-filled ~20 MB upload. A palette-driven decoration sync (`sync_decoration_variant`) rasters a missing tile set on one thread and installs it from the cache when it arrives; panel, pearl and render syncs stay synchronous. `MAIN_BUSY` names `fade_launch`, `fade_retarget`, `warm_prime` and `warm_release`. B0474: installing a staged scene on the main thread names its renderer prepare and its GPU upload (`panel_prepare` and `panel_upload` inside `panel_ui:<event>`, `ui_prepare` and `ui_upload` for other views), so a long `panel_ui:Worker` turn shows which part it was. B0475: a warm fade's rest is named `fade_rest` (its `malloc_trim` inside), a staged wallpaper buffer `wallpaper_stage`, and `MAIN_BUSY` ends with `runq_wait_ms`, the main thread's run-queue wait since the previous iteration (from its schedstat, wake-up latency included; absent without one), so a turn whose wall exceeds its CPU says whether it waited for a CPU or was blocked; `WALLPAPER_FADE_FINISH` ends with `rss_mb`, the resident MiB after the finish. B0476: a warm fade's rest no longer trims the heap in its own turn (3-19 ms per step at the fade's end, inside the next step's motion); the heap is trimmed when warm mode's release finishes the runs, after the host turns warm mode off. B0477: a draw's decoration sync that misses only on the variant while the palette's background raster is pending or running keeps the shown tiles until it lands (B0387), instead of rastering every output's tiles inline in the draw that follows the tween's last step (16-18 ms); a background sync is named `decorations_bg`. B0478: a staged frame the provider calls palette-only, on an output that adopts it (B0341: resting, or a fade heading to its pixels), builds no SHM buffer ahead of its confirmation (the daemon's confirmation of a picked image copied ~8 ms per output mid-fade); the buffer was only a head start, since an attach without it builds one from the frame's pixels. B0434: caching a tile set of a new decoration variant drops every other variant's cached sets (the variant counter never repeats), so dead sets do not stay resident; nothing is re-rastered.

## Cold panel fallback (B0390)

A panel spec's `fallback_factory` scene is no longer presented unbaked. A cold open hands it to one short-lived `bead-fallback-bake` thread, which runs the worker's bake on a fresh cache at the transaction scales. It uses Dense, or the worker's policy when the spec is GL and its transport is ready. The result is installed only by the same open (panel and close epochs), while the panel is targeted and before the worker's first scene, which wins; the draw then adopts it in O(1). Live before: the first Strand open in a process prepared every raster on the main thread (`draw_panel` prepare 1252 ms under a throttle). `PANEL_SLIDE` appends ` slide=none` for a zero-duration (slide-less) open. `activate` (first EGL surface and uploads) still runs on the main thread.

A host may set `Options.panel_fallback_delay_ms` (default `None`: today's behaviour). A cold open of a `fallback_factory` panel then keeps its baked fallback hidden until that long after the open; if the worker's first scene lands first, the fallback is never shown and the slide starts on content (the motion clock starts at the first committed frame), otherwise the fallback shows as before (B0404). It only delays; no other panel changes.

A CPU presenter in snapshot mode (one accepted CPU preparation) sent PrepareCpu for every changed scene with an image, and the worker replaced its warm cache with the snapshot's, which under Dense holds no entries: the floating Today pearl rebuilt ~95 rasters per Model stage. A Dense worker's PrepareCpu now keeps its own cache (the request still serves the presenter), and `prepare_on_ui` leaves snapshot mode through `resume_prepared` once a matching dense worker frame arrives (B0396). The UploadOnly adoption path (B0336) is unchanged.

## Pending images (B0466)

The panel worker reports `SceneSource::images_pending` after every stage it builds and when the B0377 prefetch drains, so a host can hold an entrance exactly until its images are ready. Cost: one trait call per stage plus one per drained batch.

## Trace-state release check (B0468)

The `--trace-state` closed-panel assertion that no image pixels survive (`PANEL_IMAGE_RELEASE`, still printed) runs only when no warm source budget is set, because a panel parked into the warm source cache keeps its worker frame and rasters on purpose.

## Seeded panel scale (B0469)

`Options::panel_scale120` lets a host seed a panel app's first bake scale (the panel output's scale in 120ths) so a fresh process's first prepare does not bake at 1.0 and re-bake after the configure; the configure still overrides it (B0451's `panel_scale`).

Parked (B0472, commit 38610df0, reverted 2026-12-03): a panel surface's `scale_relayout_pending` gate can stay set with no relayout in flight, so the panel keeps its old or empty buffer until something unrelated draws it. The worker queue never loses a Relayout; the flag sticks when the Relayout finishes without a frame at the surface's scale:
1. a panel app's first load fails at a fractional scale (no bar in the process), and its Relayout then returns no frame; the panel opens empty (the B0451 class of missed AI panel opens);
2. a Relayout bake at a larger output scale fails (over the raster budget), so a panel moved to another screen keeps its old scale until its content changes;
3. a native pearl's window placement fails on an output at a different scale.
All three are failure paths: none was reproduced, and the reading found none on a normal open on niri. It does not depend on the B0469 seed (the same holds with the 1.0 default). A synthetic worker test (a source whose Relayout returns no frame) does reproduce the hold at source level, with no seed. Fix option (a), untested: make the gate ask `SceneSource::in_flight()` (pending > 0) for companion surfaces only, keep `deferred_updates()` for bars (a bar's source at draw time is the output session's worker source, swapped into `self.runtime`), and draw once when a worker packet arrives with the flag set. B0473 drew bars on a packet too; it was dropped, since only companions are known to need it. Reopen before any host adopts the seed, or sooner if anyone sees an AI panel open empty or a panel keep the wrong scale after moving screens. A cheap reproduction: a panel app whose first load errors at 1.5x.

## Why a view rebuilt (B0561)
With profiling on, a markup rebuild logs `MARKUP_REBUILD read=<store>` (the first recorded read whose value changed, name only; `read=none` when another dependency forced it) and each fresh Luau VM logs `MARKUP_VM_NEW reason=first_build|idle_release|i18n_epoch|globals_not_clean|failed_build`; a `Repeat` row's id prefix is built in one String instead of one `format!` per key byte (same ids), and each frontend keeps the shared bytecode `Arc` instead of a private 0.15-0.33 MB copy.
