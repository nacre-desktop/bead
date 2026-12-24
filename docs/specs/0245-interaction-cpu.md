# 0245 — Shell interaction CPU

Status: phase 1 complete; phase 2a implemented; phase 2b framework changes verified.
Host integration and desktop validation against the ~1%-of-one-core goal remain pending.

Phase 2a serializes recovery JSON once before writing; atomic replacement and syncs remain unchanged.
Across sessions, identical bundles skip data writes only for private, same-user regular files/directories.
Missing, corrupt or insecure snapshots take the normal save path; recovery loading is unchanged.
D1/no-renderer/count1: 5,207 / 525,399 encoded bytes use 1 data write versus 2,599 / 262,695 previously.
D1/no-renderer/CI2: full CI passed, including recovery/atomicity/privacy tests. The JSON vector adds transient memory.

## Method

Labels are `host/renderer/run`; H1 is the AMD integrated-GPU test host.
H1 uses a private headless parent compositor and nested stock compositor,
1920×1080, scale 1, 60 Hz, private HOME/XDG and activation-free D-Bus,
identical fonts, palette, static wallpaper, and synthetic service fixtures.
The copied private-session resource benchmark harness provides interactions,
process-tree CPU/PSS/context sampling, memory guards, cooldown, and cleanup.
Original harness files are untouched; raw evidence stays untracked.
Each arm has 60 seconds without the shell, 60 seconds initial idle, six
10-second interaction cycles, and 30 seconds rest, then UI evidence.
Each cycle opens/closes launcher and dashboard with 0.8-second open waits,
switches workspaces 2→1→3→1 with acknowledgements and 0.3-second waits,
then sends four notifications 0.2 seconds apart. Close/open transitions overlap.
These short arms do not remeasure the long-duration steady-idle advantage.

H1 host revision `74baf744d` uses framework `5c0e3136`; scratch `profiling`
inherits release, retains debug symbols, and sets `-C force-frame-pointers=yes`.
H1 captures use a private 4-GiB/no-swap scope, exclusive lock chunks below
590 seconds, and three cooldown readings 10 seconds apart within 2°C of baseline.
CPU is percent of one core for the shell process tree; host services are separate.
PPT includes CPU and integrated GPU. PPT, GPU busy and VRAM deltas are whole-host
interaction means minus each arm's no-shell baseline, not per-process readings.
Detailed diagnostics use a separate binary with logging-only frame identity,
geometry, timestamp and repair-area additions; these runs do not supply power results.

The host's `--renderer cpu|femtovg-gl` and `--panel-renderer` select
`bead_wayland::Options.renderer` for bar and panels; notifications remain CPU.
`BEAD_LAYER_REVEAL=0` holds animation policy constant. Setting it to `1` additionally
requires the reveal protocol and contour data; that compositor offload is unmeasured.

## Reproduction and renderer comparison

| Label | Shell CPU | PPT Δ W | GPU busy Δ pp | VRAM Δ MiB |
|---|---:|---:|---:|---:|
| H1/auto/base1 | 9.26% | — | — | — |
| H1/auto/base2 | 9.26% | — | — | — |
| H1/CPU/cpuA | 9.18% | +0.197 | +2.91 | +18.91 |
| H1/CPU/cpuB | 9.26% | +0.202 | +4.25 | +18.94 |
| H1/GL/glA | 9.16% | +0.247 | +5.95 | +64.43 |
| H1/GL/glB | 9.16% | +0.221 | +1.98 | +65.08 |

H1/auto/{base1,base2} proves SHM for bar, launcher and dashboard and satisfies the
agreed factor-of-two reference reproduction gate. Revision and settling windows differ
from the reference; this experiment does not isolate their effect.
H1/CPU/{cpuA,cpuB} versus H1/GL/{glA,glB}: median CPU is 9.22% versus 9.16%,
median PPT delta +0.199 W versus +0.234 W, and GL adds 45.8 MiB VRAM.
GL alone does not approach the goal; the small power difference is uncertain with
these samples and GPU busy varies widely. GL buffer transport is verified for all
core surfaces with no CPU fallback. Earlier H1/auto/{cpu1,gl1,cpu2} are excluded:
the first tmux launcher dropped renderer environment variables; all actually used CPU.

## Per-step accounting

All rows: H1/CPU/diag-cpu, summed over the six cycles. Close frames are assigned by
that surface's latest command, including overlap with the next panel's opening.
Pixels are millions: semantic damage / actual SHM repair. Full means whole-buffer
repair; the other frames use partial repair. Thread CPU excludes scene-worker work.

| Step / surface | Frames | Full / partial | Pixels M | Frame CPU sum ms | Frame wall median ms |
|---|---:|---:|---:|---:|---:|
| Launcher open | 121 | 6 / 115 | 62.70 / 63.22 | 88.63 | 0.507 |
| Launcher close | 24 | 12 / 12 | 12.90 / 12.90 | 33.03 | 1.171 |
| Dashboard open | 153 | 6 / 147 | 19.72 / 23.54 | 116.14 | 0.401 |
| Dashboard close | 57 | 5 / 52 | 31.56 / 32.66 | 29.10 | 0.432 |
| Workspace / bar | 180 | 0 / 180 | 0.224 / 0.305 | 34.66 | 0.189 |
| Notification arrival / bar | 34 | 0 / 34 | 0.056 / 0.083 | 2.66 | 0.060 |
| Notification lifecycle / overlay | 136 | 54 / 82 | 10.25 / 10.25 | unavailable | 0.208 |
| Settling / bar | 8 | 7 / 1 | 0.672 / 0.672 | 7.32 | 0.968 |

H1/CPU/diag-cpu core-frame wall splits, milliseconds summed: decoration 10.55,
pose 17.12, prepare 39.89, damage 14.19, repair/fallback 7.42, paint 208.72,
commit 15.75. These are render-thread stages, not end-to-end command latency.
Overlay render wall totals 51.75 ms; its stage/thread-CPU split is unavailable.
Overlay repairs are replayed from protocol buffer identities and semantic damage
using the pinned buffer-history/adoption algorithm; outside-repair copies total
0.761 M pixels. The CPU core paths log repairs directly. GL draws whole targets
in its early-return path, so CPU `UI_FRAME` stage counters do not cover GL frames.

## CPU profile and ranked causes

H1/CPU/perf-cpu: frame-pointer `cpu-clock:u`, 499 Hz, all process-tree threads,
user-only callchains, exact interaction window; 1,246 samples, none lost.
Process accounting is 2.68 seconds user plus 2.94 seconds kernel: 52.31% kernel.
Kernel profiling is forbidden by host policy; that share is not assigned to a function.
The table scales user samples by the measured 47.69% user share. Exclusive groups
partition sampled user CPU by nearest relevant caller; inclusive columns overlap.

| Group | Exclusive % shell CPU | Inclusive % shell CPU |
|---|---:|---:|
| Luau evaluation | 13.09 | 14.24 |
| Recovery persistence | 6.35 | 6.35 |
| Layout / UI construction | 5.01 | 18.49 |
| CPU rasterisation | 4.90 | 6.12 |
| Scene build / preparation | 1.99 | 18.68 |
| Wayland / event loop | 1.95 | 6.16 |
| Image / text | 1.53 | 1.99 |
| Damage computation | 0.08 | 0.23 |
| SHM copy; animation ticking | no exclusive samples | 0; 0.08 |
| Other / unresolved user; kernel | 12.78; 52.31 | — |

H1/CPU/perf-cpu top self hotspots (% user CPU): unresolved libc address 11.08,
Luau execute 5.30, free 2.17, write 1.77, malloc 1.52; blend-over is 2.33% in
perf's non-inline self report. Top useful inclusive stacks: generation materialize
39.33%, UI session update 39.00%, frontend build 29.13%, recovery save 13.32%.
Idle wakeups are not separately attributed by this interaction-only user profile.

Ranked cost centres overlap: recovery/write-heavy workers dominate; Luau/layout/scene
construction consumes 20.09% exclusive shell CPU; raster consumes 4.90%, mostly partial.
H1/CPU/task-cpu uses the primary binary plus an external 100-ms per-thread accounting
sampler: 18 threads exceeding 20,000 writes account for 59.36% of shell CPU,
including 45.63% in kernel time, and 99.80% of 1,791,931 write calls.
They account for 86.49% of kernel CPU; their work also includes UI construction.
Snapshots miss exited-thread tails, so these are observed lower bounds, not syscall
stack attribution. Recovery's 6.35% user share remains the directly sampled function cost.
H1/CPU/diag-cpu records 18 first-generation recovery saves in the interaction window,
1,813,962 write calls and 6,318,513 bytes, about 3.48 bytes/call including logs.
Fresh panel/overlay sessions repeat first-presentation saves; the fingerprint guard
only deduplicates inside one session. `serde_json::to_writer(File)` writes byte-vector
JSON without buffering. This explains a renderer-independent syscall workload,
but does not prove all kernel CPU belongs to recovery. GL's negligible CPU gain
is consistent with the relatively small measured raster share.

## Phase 2 plan

Savings below use H1/CPU/{perf-cpu,task-cpu}, not measured fixes;
percent means share of current shell CPU, and candidates overlap.

| Priority / candidate | Estimated saving | Power / memory trade-off | Risk |
|---|---|---|---|
| First: buffer recovery writes; preserve atomic rename and sync | Targets 45.63% observed kernel CPU in write-heavy threads; saved fraction unknown | Likely less CPU/PPT; small bounded writer buffer | Low implementation risk; preserve flush/error/durability semantics |
| Reuse unchanged recovery bundles and warm UI sessions/static layers across close | Up to 26.44% proven user share, plus unassigned kernel; depends on reuse coverage | Less rebuild/PPT; measure retained UI/assets memory | Stale state, resource invalidation, recovery files, lifecycle |
| Cache static UI evaluation/layout independently of animation pose | Up to 20.09% ceiling; target repeated materialization | Less CPU/PPT; retained scene/layout memory | Invalidation and dynamic bindings |
| Damage-only panel raster / avoid full repaints; cache static raster layers | Below 4.90% raster ceiling; existing partial repairs limit gain | Less CPU; cached pixels cost memory, copying costs bandwidth | Reveal contours, buffer history, stale/blank frames |
| Fewer animation frames | Below raster+animation work ceiling; no measured target | Less CPU/GPU/PPT, little memory change | High smoothness risk; preserve duration/easing |
| GL for animated surfaces / compositor reveal | GL alone measured 0.06 core-pp median gain; reveal saving unmeasured | Observed GL +45.8 MiB VRAM and +0.035 W median PPT | Driver/contour fidelity, first-frame and reversal correctness |

Run the smallest buffered-writer experiment first, then session/static-work reuse;
reprofile kernel/syscall costs before promising the target. Alternate controls,
measure CPU **and** PPT, verify smooth transitions, and retain the steady-idle lead.

## Phase 2b — warm source and static layout reuse

Status: framework checks passed; host integration and desktop acceptance pending.

The unit is rebased onto phase 2a on main (`9b065d1a`); the release measurements
below retain their original baseline and candidate revision identifiers.

The teardown is in the framework: `select_panel` releases the previous named
worker when selecting another view, bypassing the ordinary 120-second same-view
keepalive. Overlays release their worker after closing. The host factory then
constructs a new session. Changing `retain_when_closed` alone does not fix named
view switching. Native scene motion already applies offset/opacity to prepared
content; arbitrary Luau `ui.animate` values can change layout and remain dynamic.

A root Panel's bound `open` property now patches `Scene.motion.open` using the
existing materialized cache. Structural uses of the same binding still relayout;
palette, viewport and source invalidation retain their ordinary paths.

`Options.warm_source_budget` opts into a shared, bounded dormant-source cache;
its default is zero. A source must declare a conservative ownership bound through
`SceneSource::warm_retained_bytes` and implement `resume` to refresh its host inputs.
Only closed, settled workers can park. Requested entries leave the cache before
the retiring view enters, so alternating two views needs one dormant slot.
With a budget (B0392), a closed docked panel that can park does so 2 s after its
close settles (its surface unmaps), not at the 120 s keep-alive; a reopen within
those 2 s stays live. A view switched away mid-close waits in one closing slot: the
cache acknowledges that source's own clean packets without a surface and parks it
once dormant; any other callback, a request for it, or 2 s without the ack drops it.
A prepared panel that was never shown (B0405) hears `PanelVisibility(false)` once at its
release and waits in that slot, so it parks like a closed one and drops its host leases;
a source that already heard its close parks at once, with no second one.
B0565: the closing slot holds one source per view, so another view's release no longer drops it, and a prepare never shown (it has no surface) waits for its packets until a request for its view, a newer prepare of it or a 15 s backstop instead of 2 s, then parks under the usual budget with a palette committed meanwhile staged after its own packets; a first prepare that stalled 5-8 s was dropped at 2 s, so its view's first open ran cold (165 ms against 17 ms warm).
An open view replaced by another (B0409: control open, then the launcher) is released as closed too: it hears its close the same way and parks once that is acknowledged, so switching back is a warm reopen instead of a cold one.
A reopened panel's surface is created at its view's last open content extent (B0412): it is recorded when an open panel scene installs, parks with the source (closing slot included) and comes back with it, and a kept view uses its own, so niri configures the content's size on the first commit and no buffer waits a redraw for a second configure; a cold, never-shown view keeps its fallback's size, the extent never crosses views, and a size that changed meanwhile resizes as before. It adds 8 bytes to each parked entry, inside its admission charge. A prepared view that was never shown takes the extent from its staged closed scene (B0413), but only while no open extent is known and only at that scene's open pose: a slide's `open_y`, or the layout's margin offset (`-bounds.y`), which is where the presenter poses an open panel; the slid-out offset exists only on the host's posed copy, and a closed scene that carries one records nothing. Its first open after the start prewarm is then created at its content size as well.
A closing source waits through its own `CompanionVisibility(false)`: a view that hears its close may ask to be closed (Nacre does when a closed scene meets `panel.open`), which carries no state, so a replaced view still parks; any other request or payload still retires it (B0414).
A parked view takes a settled wallpaper palette in the background (B0416). A trailing debounce re-arms on every palette commit (one-shot 1 s timers with a generation, never a periodic one), so palette churn such as a video wallpaper stages nothing; 1 s after the newest commit, and unless a visible palette fence is in flight (its own commit re-arms it), every parked source stages that palette. The worker bakes this one stage although the view is closed (a narrow exception to B0351), its packets carry no fence palette, and the warm cache acknowledges them as it does a closing source's (stage, commit), so the source stays parked and is dormant again; an error or any other event still retires it. The closed bake covers the open scene: an open-binding change only flips `motion.open`, raster keys ignore position, and the idle trim keeps what that bake touched, so the next open builds no raster for the palette (a reveal and a slide panel, tinted text and image, CPU and upload policies: 0 against 1-2 today). Content that itself reads the open store relayouts closed and may still bake at its open. Memory: a text slot replaces its raster in place, an image's previous variant goes at the idle trim 250 ms after the bake, and the host's current scene is replaced at the commit, so the old palette's rasters are freed, not added. The admission charge is not re-read: a palette changes colours, not raster sizes, and a re-read before the trim would count the previous variants. A view taken while its background bake is in flight re-stages the newest palette as before; those packets are transactions ahead of its resume, which never shows them.
A text slot keeps its previous raster variant like an image slot (B0424), so an A, B, A flip (focus ping-pong, hover ink, palette A/B) bakes two rasters, not three. The cost is at most one extra raster per changed text; the previous variant is evicted first under budget pressure and dropped at the idle trim and on look retirement.
`Session::set_projector_frames(false)` (B0426, opt-in; the default keeps every staging projecting): a staging with no store change whose only reason is a due animation (a looping `ui.pulse` stages every display frame) skips the host projector, both calls, if a projection ran less than 100 ms ago (fixed shortcut). The staging that ends the animation, and any model change, project as before; wakeups during a pulse are seen within 100 ms. The animation frame rate is unchanged, only the projector cadence. A host opts in per view whose projector does not need a per-frame clock read (deadlines, relative times). No timer, no memory.
The image crate's `pnm` feature (B0427, no new package in Cargo.lock) lets a host send raw PAM frames instead of PNG, skipping the encode and decode. Cost: a raw frame holds about 4x the bytes of its PNG in the shared asset Arc; Platform measures it against the memory gate and drops the feature if it is over.
On the CPU presenter (`ImagePolicy::Dense`, B0428) a shadow's raster is its Gaussian template, keyed by radius, blur, alpha, scale and template size instead of the rect, and paint draws it at the rect's size through the nearest nine-patch `shadow_raster` composes, so the pixels are unchanged and a shadow whose box resizes (a widening island, a sliding pill) bakes once instead of every frame. An image with `bake_size` is baked once at that size and drawn scaled (nearest), as GL already did; at rect == bake_size it is the old raster. Only a plain fill does (B0428b): an image with a corner radius, a clip polygon or a cover crop keeps its exact per-rect raster on the CPU presenter, since a stretched bake squashes its corners (a host's rounded veil ramp lost its corners). A pinned (B0156) shadow, GL and the upload policies keep per-size rasters; an alpha fade still bakes per alpha. Paint gathers a stretched raster's rows through an index map, and its damage is its drawn extent: the old and new bounds, not a texel delta. So a resizing shadow whose left edge stays (the bar's workspace pill) repaints its old and new bounds each frame where it bakes nothing; Platform measures that pill's paint ms. B0598: a stretched raster painted first onto cleared damage takes the copy path through that map instead of `blend_over` (source-over onto zero is the texel), so the side panel's open and close fell from 6.07 to 3.27 and from 5.29 to 2.70 Mcycles per frame (-46 %, -49 %; `blend_over` 3.2 to 0.15). GL draws rasters 1:1, so a GL cache never adopts a prepared frame holding a stretched raster (a Dense frame reaches it in the B0336 CPU-to-GL handoff or from a B0390 Dense fallback bake) and prepares its own. Memory: at 1.5x a 534 x 87 px island shadow (186 KB) becomes one shared 126 x 87 template (44 KB). B0458: the open-state frame the worker prepares before the first pose (`Motion::parts` still empty) kept the panel's own revealing shadow 1:1 too (`Scene::reveal_parts` picked it), so the reveal slides that shadow's edge band instead of re-rastering it at the revealed size every frame (a blur-10 islands panel cost 143 ms of `shadow_raster` per open). B0622: on the CPU presenter that shadow is its stretched template too, at rest, in that frame and in a slow-path pose, and its edge band reads the drawn texels through per-axis index maps (the ghost band from its template), byte for byte, so bar-with-panels' status panel runs no `nine_copies` or `pixel_difference`: cycles a frame fell 10 % (status open), 20 % (grow), 16 % (shrink) and 26 % (close), and 8 % and 6 % for the side panel's open and close, while painting the stretched pose costs the main thread about 0.03 ms more a frame. B0460: the worker also builds a revealing panel's edge template while it bakes that frame and carries it in `Frame::edges`; the presenter adopts it, so the first reveal frame does no `build_edge` on the main thread. B0467: a trimmed (parked) worker keeps only the templates its kept frame already carries, which share that frame's pixels (no extra resident bytes), so a warm reopen builds no edge on the worker either; B0460's first version cleared them and added ~0.85 ms to every warm reopen's wait for content. B0462: a bake with several new images bakes them on up to 4 scoped threads (half the cores) instead of one after another, so a stage of many images costs about its slowest share; one image bakes on the worker thread as before, and a bake that fails beside its siblings (shared scratch) is retried alone. No timer.
Frame 1 of a panel open is the invisible held pose (B0312, spec 0263): compose time there is open latency, not a stutter.
B0465: the process-wide SVG raster cache shares its rasters (`Arc<Pixmap>`) instead of copying the whole raster on every hit and every insert, so a hit copies nothing and the live raster and the cache entry are one allocation; callers that need an owned or mutable Pixmap take `Arc::unwrap_or_clone`, which copies only when the cache kept the raster. Pixels are unchanged.
Parked (B0471, reverted, 2026-12-03; commit acecdc66): an opaque rounded fill on a full repaint memset an inner rect (inset ceil(rp - (rp - 2) / sqrt 2) device px, at least 2048 px) and rasterized only the ring around it (even-odd, same mask and transform). It was byte-equal to the single fill in a test over scales, offsets, radii, pills, borders, clips, translucent fills, both pixel formats, big card sizes and shapes cut off each side of the surface (the red: the inset two pixels too small fails the test). A dashboard-like layer (1572x1071, six big opaque fills) painted 3.39 -> 1.32 ms at the median on a fresh target (2.84 -> 0.80 on a pre-touched one, M_MMAP_THRESHOLD 4 MiB), about 48 product lines. It was dropped because that saves about 2 ms of CPU per panel open, under 1 % of the shell's 260-350 ms per open, which per-open measurements cannot resolve, and frame-0 compose is not a visible stutter. Reland it as one unit if the paint_rounded total ever shows up in the whole-session interaction CPU.
B0432: the worker queue merges adjacent `Model` stagings that are both empty (a host wakeup carries no data), keeping the newer job and its scales, so a panel open's handshake runs the host projector once per burst of wakeups (a launcher open ran it 12-13 times, 7 of them 35 us apart behind the first markup staging) instead of once per wakeup. Only adjacent jobs merge: a `Model` with keys, a click, a key, a resume or a content scroll between two stay barriers, and the first wakeup into an empty queue stages at once (no timer). Platform measures projections per open split at the first `panel_commit` and `PANEL_OPEN_LATENCY` resume_ms and total.
Under `BEAD_VERBOSE_LOG`, `WARM_CLOSING_REFUSED`, `WARM_CLOSING_WAIT`, `WARM_CLOSING_RETIRED` (with the event, or `event=take`) and `WARM_CLOSING_EXPIRED` name why a closing source parks late or retires cold, and `WARM_PARK_REFUSED` a park that is not dormant or over budget (B0411).
B0438: a layout pass reads the palette roles its views fall back to (`surface`, `onSurface`, `onSurfaceVariant`, `surfaceContainer`, `primary`, `outlineVariant`) once into a `Roles` value, and `surface_colors` and the per-node box and border colours read from it, instead of resolving each role by name per node (`Palette::get` 1.54 % plus `surface_colors` 1.14 % of an interaction). A role a view names itself (`fill`, `color`, `border_color`) is still looked up. The scene is unchanged; the `test-counters` feature of `bead-render` counts `Palette::get` for the test that bounds lookups per layout.
Such releases skip the immediate allocator trim; the idle trim 100 ms later stays.
Budget 0 keeps the keep-alive, the cold switch and both trims.
Surfaces, renderer instances, focus and protocol objects follow normal teardown.
Payload-free model refresh hints keep the source warm; mandatory resume polls
current producers. Reload, payload, protocol and error callbacks evict the source.
Hidden views do not run model updates or retain a queue of events.
A worker that ran image/CPU hydration parks only once every such job it was sent
has finished and a later mirror re-read its retained bytes; never while one is in flight.

B0512: a panel app started with `Options::app_parked` prepares its default panel at start (the `bead.panel prepare` path, no surface) and arms no release timer for it, neither the prepare's 2 s release nor the closed panel's 120 s keep-alive, and a panel release never ends the process (`should_stop_app_after_panel_release` with `parked`). Every open, however long after the last close, takes the warm path of a reopen within the keep-alive. Nothing is armed while it sits closed. SIGTERM, SIGINT and `bead.window close` end it (B0512b: in a panel app with no window open, that call quits the process; it used to be a no-op). The host decides which app is parked and stops it when it should go.

B0514: the main loop runs with no dispatch timeout, and a calloop lifecycle hook marks the watchdog idle right before the loop blocks and active right after it wakes, before any handler, so an idle process wakes neither the main thread nor `bead-ui-watchdog` (they woke 1.00 and 0.20 times/s), while a handler still running 6 s after its wake aborts with `WATCHDOG code=main_loop_timeout` as before.

B0621: at that deadline the watchdog reads the watched thread's state from `/proc/self/task/<tid>/stat`; a thread blocked in IO (state D, as on a frozen filesystem) logs one `WATCHDOG code=main_loop_io_wait` line and is re-checked every 1 s instead of aborted, until it has been out of D for 6 s or the stall reaches 120 s (limit/6, a limit and 20 limits); a beat starts the next stall fresh, and an unreadable state aborts as before.

Reopening uses the normal surface path with an acknowledgement barrier before
showing cached content. Palette and visibility updates precede resume (B0410: the
accepted palette again returns no scene from `Session::set_runtime_palette`, so it
costs no Luau or layout pass; the Settled packet still carries it for the fence); failed
validation cold-creates the view. `Session::sources_current` checks accepted source
bytes, palette and watcher revision without evaluation, including during staged
store/layout updates. Staged source reloads still use `check_sources` and atomic
commit. `current_scene` exports accepted content without rebuilding. Hosts must
also refresh their own models, account for changed geometry, and validate again
before accepting the resumed transaction. Recovery persistence is unchanged.

### Measurements and acceptance

D2/CPU/bench2 compares `fa28eea6` with `daaf5b19` in an Ubuntu 24.04 container,
Rust 1.99.0 release build. The compositor-free fixture has 300 bound list rows
and six open/close cycles. Preparation and display use separate caches, matching
the worker/render ownership boundary. The initial harness incorrectly shared
those roles and is excluded from the following tables. Numbers are medians of
six cycles; timings include allocation instrumentation and are not shell CPU usage.
Cold creates a new Session per open;
resident keeps one Session and prepares its content once before the cycles.

| Metric | Baseline cold | Baseline resident | Candidate resident |
|---|---:|---:|---:|
| Open: UI + preparation + display adoption, ms | 30.880 | 1.668 | 0.477 |
| Close: same stages, ms | 1.735 | 1.704 | 0.479 |
| UI open alone, ms | 11.159 | 1.281 | 0.091 |
| UI close alone, ms | 1.338 | 1.300 | 0.096 |
| Allocation calls/open, all measured stages | 63,376 | 15,077 | 6,434 |
| Allocation calls/close, all measured stages | 15,077 | 15,077 | 6,436 |
| Luau evaluations/open-close cycle | 1 | 0 | 0 |
| Materialize calls/open-close cycle | 2 | 2 | 2 (cached patches) |
| Layouts/open-close cycle | 2 | 2 | 0 |
| Builder preparation calls/open-close cycle | 2 | 2 | 2 |
| Raster builds/open-close cycle | 301 | 0 | 0 |

The candidate's cold open remains 30.164 ms: warm retention, rather than faster
initial construction, supplies that saving. The separate worker tests exercise
actual source admission/resume; the table isolates Session/render work and does
not claim that the measured production host has enabled retention. It excludes
host refresh/source-validation I/O, worker scheduling, surface creation and raster
painting.

Both revisions' 360 prepared pose frames have **zero** evaluations,
materializations, layouts, display scene preparations, raster builds, and
allocation calls. Median frame preparation is 1 microsecond (maximum 5).
This confirms the existing pose-only path; it is not a new animation speedup.
Model expansion/restoration, successful atomic reload, and rejection of invalid
source without replacing the accepted view also pass in this harness.

Candidate retained Rust allocation delta is 3,013,712 bytes (2.87 MiB) for the
Session plus exported scene, and 10,609,771 bytes (10.12 MiB) with the synthetic
CPU builder/display content retained. Peak tracked allocation delta is 10.41 MiB.
These exclude worker stack and untracked native/shared ownership; they are not
RSS. Behavior/markup VM diagnostics are 533,576/1,566,692 bytes and must not be
added to allocator deltas as though their ownership were disjoint. Production
panel memory cannot be inferred from this text-only fixture.

Executed benchmark command: `cargo test -p bead-ui --features test-counters
--release --locked -j2 panel_open_close_baseline -- --ignored --nocapture`.
The pre-final focused suites passed: 164 Wayland, 128 renderer, and 186 UI tests.
Actual-worker
tests retain one factory across six reopens and two factories across six A/B
cycles, for both slot kinds with one dormant-entry budget. They also cover pending
transaction rejection, coalesced input readiness, budget eviction, epoch isolation
and rejected resume. The small actor fixture declares 16 KiB of source ownership;
its admission charge is 2,117,910 bytes against a 2,118,934-byte test budget.
This is a conservative admission proof, distinct from the 300-row heap measurement.
Warnings-denied Clippy caught a deprecated atomic spelling, corrected to
`try_update` before the final gate. D2/CPU/CI5 passed the complete
`.github/workflows/ci.yml` replica on rebased revision `ba11a057`, including formatting,
boundary/negative controls, workspace Clippy/tests, all renderer feature checks,
every example app and minimal-host proof, private service/network/tray/clock proofs, and
all per-manifest dependency/license checks. Source checksums matched before and
after the run. The final follow-up changes documentation only. Cargo-deny's
existing locked `async-executor 1.14.0` yanked-version warning is non-fatal.

Dormant admission charges include the declared host bound, a conservative worker
stack allowance (at least 2 MiB, increased for larger `RUST_MIN_STACK` requests),
prepared/raster cache charges, and actor/cache metadata. Thread creation retains
Rust's existing stack policy.
Shared budget handles may be counted conservatively more than once. Hosts must
include opaque shared fonts and uncharged tree metadata in their declaration;
unknown ownership stays cold. Admission charges are not measured resident memory.
No additional dormant retention is enabled by default. A real host budget and its
retained-memory measurement remain part of host integration.

The measured host has not implemented these opt-in contracts. No desktop grant
or owner live audit has been supplied, so there are no phase-2b shell CPU/PPT or
look-and-feel acceptance results, and the approximately 1%-of-one-core goal is
not established. Raw harnesses and logs remain untracked.

## Phase 2c — UI hot paths: hover and focus patches, allocation churn

Scope: the UI-side items of the hot-path audit (B0252): hover/focus as cache
patches instead of rebuilds, `Stores` copy-on-write, cache-hit read tracking,
the per-node String churn and global locks in `ViewSpec::from_raw`, Taffy id
keys, and the raw-view cache's redundant deep compare on animation frames. No
rendered output changes: each patch is asserted primitive-for-primitive, clip and
node-box equal to a rebuild from a fresh generation.

`bead.hovered`, `bead.focused` and `bead.focus_visible` are no longer structural
in the materialized cache. Hover only ever changes a view's box fill and label
colour (`layout::surface_colors`), so the cache records both colour states for
every node-bearing view and recolours in place. A box that only one hover state
draws (a transparent idle fill with a `hover_fill`, or the default hover fill of
an unfilled button) is inserted in front of the view's own primitives or removed,
renumbering later layers and clips; a view that drew nothing (so culling cannot be
told apart) and an uncoloured empty `TextInput` (placeholder colour) still
rebuild. The focus ring moves with its control, including under scroll; appearing
or leaving still rebuilds. A text patch on a hovered or selected label now keeps
the label's hover/selected colour, which previously fell back to `onSurface`.

`Stores` holds its two maps in `Arc`s with copy-on-write commits, so staging a
transaction no longer copies every store; `from_raw` reads the sans family and
text style once per build and borrows string properties and the Taffy id keys;
cache-hit resolves record a read name once instead of allocating per binding.

`Stores::commit` drops unchanged values before validating, so an unchanged list is never serialised, and a list's 1 MiB cap is counted through a stopping sink instead of an allocated buffer (B0560).

B0579: `Session::scroll_step_regions`, which the worker reads for every packet (once per pointer event even when nothing changes), copies only the ids of nodes with `scroll_steps`; it copied and dropped every node's id, one allocation per node per pointer event (the no-change pointer sweeps of the 22 Dec bench allocated 22-81 times per event).

B0579: a hover whose target is unchanged borrows the hit node's id and returns before building a change set, so `Session::hover` makes 0 allocations for such a pointer event (2-3 before: the `bead.hovered` key, the map and, over a control, a copy of its id); a changed target, a leave and a canceled press still update the store.

B0579: the focused input is read borrowed, so `Session::surrounding_text` makes 1 allocation (the text it returns; 7 before) and `Session::focused_masked` none (3 before); a worker reads both for every packet while an input has the focus.

B0579: pointer motion over a bar copies no output data on the main thread: the output's info (up to 5 allocations: make, model, modes, name, description) is read only when the pointer enters a panel-preparing region, and the active input output's name only when the pointer changes output (up to 7 allocations per motion event before).

B0586: a hover that stages nothing, with no other source call since the worker's last mirror read, shares that mirror (an `Arc` clone) while the state revision, the resource and restore counts, the retained bytes and the six flags are unchanged and no deadline, drag visual or resource line is live, because a source with a revision derives its regions, scroll regions and focused text only from committed nodes and stores (which move the revision), editors (which a hover never touches) and fields fixed at construction: 0 allocations per such packet instead of the mirror and a copy of every input region (1 to 3 each), scroll region and focused text (5 for the test's one-region view).

B0586: bar pointer motion finds the hovered prepare region in the regions a worker's mirror lends (`SceneSource::input_regions_ref`, a default method that returns `None`, so other sources are read with `input_regions` as before) and copies the hovered target only when it changes: 0 allocations per motion instead of 1 plus 1 to 3 per input region, and 1 more over a region that names a view (the test's lookup over two regions: 0).

B0586: the worker names a hover, drag, local drag or model job with a static `WORKER_BUSY` kind (the same bytes as the formatted `Stage/<event>`) and finds a kind its two busy windows have already counted by reference, so such a job allocates no kind (4 before: the event name, the formatted kind and a key copy per window).

B0586: the worker moves a staged job's own scales into `SceneSource::scales` and keeps its bake copy in place, so a stage copies no scales on the worker (1 allocation per staged job before; the host's copy into the job remains).

B0586: the main thread's `ui:` busy label is static for output, panel, window, hover, drag, worker and model events, with the bytes of the formatted label, so a pointer motion and its packets build no label (2 allocations per `ui()` level before: the variant name and the label).

B0586: a bar whose edge hosts no lip returns from its lip pointer check before copying its output's name and info (6 allocations per pointer event on bar-with-panels before, per B0579's sweep).

B0599: the window shares the worker's scene by `Arc` (the source's candidate and current and the window's drawn scene; `SceneSource::stage` still returns other hosts their own copy) and hands the scene it replaces back to the worker, which drops it between jobs as no job, so a window frame deep-copies and drops no scene on the main thread (2 copies and 3 drops before). In kit-gallery fp profiles (4 interleaved pairs in a steady host state) main-thread cycles a frame fell 41 % on hover (4.10 to 2.40 Mcycles) and 48 % on press (2.76 to 1.42), and the worker took on the moved drop (+3 % and +10 %).

`ui.animate` markers (A1) were not done: 10 of the 19 call sites in the Nacre
shell pass the value through `math.min/max/ceil/clamp`, `tostring` or
comparisons, which Luau's standard library evaluates eagerly and which no
metatable can defer, so a marker is not source-compatible. The no-API-change step
remains: animation frames skip the raw-tree deep compare and the second size
walk. Luau evaluation itself stays the cost of an animation frame.

Measurements: `.lead/bench` harness (B0252, extended), oyster, ubuntu 24.04
container, Rust 1.99.0 release build, medians of 30 (microseconds / allocator
calls), base `9469cc81` against this unit, consecutive runs. Timings on that host
vary by up to a third between runs; allocation counts are exact.

| Path | base | after |
|---|---:|---:|
| bar hover crossing | 340 / 2,905 | 40 / 700 |
| bar focus move (ring) | 352 / 2,955 | 42 / 748 |
| bar bound text change (patch) | 228 / 4,296 | 98 / 966 |
| bar update with unchanged value | 11.3 / 342 | 1.7 / 15 |
| bar `Stores::clone` | 5.0 / 328 | 0.0 / 0 |
| bar `ViewSpec::from_raw` | 178 / 1,518 | 173 / 723 |
| bar `layout::layout` | 43 / 359 | 39 / 317 |
| bar Luau animation frame | 1,289 / 4,466 | 1,286 / 3,212 |
| panel (300 rows) hover crossing | 2,233 / 15,207 | 285 / 3,145 |
| panel `ViewSpec::from_raw` | 1,198-1,726 / 8,542 | 1,154-1,461 / 6,700 |
| panel `layout::layout` | 373 / 3,489 | 354 / 3,186 |
| panel scroll step (patch, first in a session) | 353 / 3,121 | 348 / 3,111 |
| panel scroll patch without commit | 185 / 3,121 | 188 / 3,146 |

Scene sizes, `TreeCache::prepare` and damage costs are unchanged. B8 is a no-op at
this layer: a session's scene never carries prepared frames (the worker bakes
every packet), so the clear in `scroll_feedback` costs nothing; the fade-frame
re-bake lives in the worker's `bake` and is a follow-up there. Taffy incremental
relayout (B6) is not done: after this unit only store-driven structure changes,
viewport changes and Luau animation frames lay out, and those re-run the
frontend anyway.

## Phase 3 — end-to-end proxy of the Platform scoreboard (B0272)

Goal: measure a whole `bead run` shell and attribute what is left (target: Noctalia,
~1.2 % of a core during scripted interaction).
### Harness (`.lead/e2e/`, kept in the unit worktree, not tracked)
`job.sh OUT RUNS name=/tree [name=/tree ...]` runs inside `nacre-ci/ubuntu-bead:current`
(sway, grim, wlrctl, pipewire; vendor cache mounted `:ro`). It builds each tree in release,
then per round runs every tree on `examples/bar-with-panels` and on `app-heavy/` (300-row
list panel, 8 tinted icons, badge, clock with seconds) under a private headless sway
(1920x1080 at 120 Hz, pixman). `arm.sh` starts sway and `bead run`; the driver script
sweeps the bar every 2 s, opens/closes a panel every 5 s, scrolls the list (8 wheel steps)
and then leaves 60 s with no input. `sample.py` reads utime+stime and voluntary context
switches per thread from `/proc`; `attribute.py` splits traced arms by `UI_FRAME` stage. Run: `SECS=40 job.sh /out/cmp 2 main=/base cand=/workspace` (SECS =
interaction seconds, default 120); `NOBUILD=name` reuses a prebuilt `/target/name`.
CPU % is of one core; wakeups are voluntary context switches/s.
### Numbers (dev-1 container, `--cpus=6`, CPU renderer)
Origin/main 9e1d8259 (3 rounds of 120 s, Nov 13): bar-with-panels 0.82-0.92 % during
interaction at ~120 wakeups/s, 0.20-0.22 % at 13 wakeups/s for the 60 s after the last
input (flat); heavy 0.66-0.71 % and 0.32-0.35 % at 19 wakeups/s; pure idle 0.02 % at
6 wakeups/s. Bead alone is below the 1.2 % target.

Base (origin/main) vs candidate (fixes below), 40 s interaction + 60 s after, 2 rounds:

| Arm | Interaction CPU | wakeups/s | After-input CPU | wakeups/s |
|---|---:|---:|---:|---:|
| bar-with-panels base | 0.75 / 0.92 % | 120 | 0.20 / 0.23 % | 14 |
| bar-with-panels candidate | 0.60 / 0.72 % | 116-117 | 0.03 / 0.03 % | 5 |
| heavy base | 0.62 / 0.82 % | 115-117 | 0.35 / 0.32 % | 20 |
| heavy candidate | 3.42 / 3.10 % | 153 | 0.12 / 0.13 % | 11 |
After input the shell is back at the idle floor (0.02 %, 5 wakeups/s) for bar-with-panels,
and heavy drops by ~2/3 (its seconds clock still repaints). The heavy interaction rise is
a harness artifact, not a render cost: in the base arms the list scroll never reached the
panel (2 panel frames in the 0.7 s scroll phase), in the candidate arms it did (79 frames,
132 ms of render CPU for 300 rows plus the off-render-thread row evaluation), so the arms
do different work. The race (panel opened 0.6 s before the first wheel step) must be closed
before the next comparison; why the base drops the wheel is not yet understood.
### Attribution (traced arms, ms of thread CPU)
1. Panel pose frames: 593 of 699 panel frames carry `motion=status`; `prepare` is 365 ms of
   990 ms shell CPU (`TreeCache::prepare` re-runs per pose frame of a resizing reveal).
2. 1 Hz seconds lease: taken whenever a folder app declares `clock`, so every second an
   empty Model event reached every registered view and was staged (~7 wakeups/s, 0.2 %
   after input). Heavy also paints 2 bar frames per seconds tick (121 per 60 s, 0.26 ms
   each), one more than needed.
3. Hover sweeps are cheap on the render thread (0.15 ms per bar frame, paint-dominated);
   50-80 % of shell CPU sits off it (worker hover/scroll evaluation, service threads).
   Named threads: `bead` (render) 66-72 %, `bead-worker` 3-10 %, rest service threads.
### Fixes landed here
- Threads are named (`bead-worker`, `bead-svc-bus`, `bead-media-tick`, `bead-scheduler`,
  `bead-audio`, `bead-reap`), so `/proc` and profilers can split CPU by thread.
- The 1 Hz seconds lease is taken only while a view's committed tree can read
  `desktop.clock.seconds` (`Session::reads_store`); minute-only clocks tick at minute
  boundaries. Tests: the lease follows a minute view and a seconds view.
### Remaining
- Fix 1: reuse the prepared frame across pose-only motion frames of a resizing reveal
  (largest render-side item, 365 ms of 990 ms): follow-up unit.
- The heavy bar still paints 2 frames per seconds tick; the driver must wait for the
  panel's first frame before scrolling.

## Slide frames reuse last frame's pixels (B0442a)
A sliding reveal (launcher, control centre: `slide_distance` = the body's extent) damages the whole
visible panel every frame, since every content item moves; `paint_slide` painted the body (the host's
art raster, or a fill through tiny-skia's mask at its AA edge) and blended the content layer there
each frame (`blend_row`, `mask_u8` in the interaction profile). A stationary reveal (dashboard) is
already band-only (`clip_difference`, `grown_band`).
- Where the last body item under the layer paints one opaque colour (`flat_colour`: a solid opaque
  fill covering the region, or a 1:1 opaque raster of one texel value there, checked once per raster
  key over the open body's inset), the pixel is that colour over the layer. `TreeCpuRenderer` keeps
  that region as last painted (`SlideCopy`: layer key, colour, layer position, rect) and copies it
  moved by the layer's integer delta (the pose is rounded); the damage around it composes as before.
  The copy is saved where each call painted, so rotating buffers and several rects per frame stay exact.
- Fallbacks (full compose): no flat colour (radial or translucent fill, a stretched or non-flat
  raster, a later body item over the region), a new layer key (a content edit mid-slide), another
  colour, no copy. Fade/opacity slides never reach `paint_slide`.
- Freed: the copy is taken at the top of `render`, so every non-slide path drops it; the end of a
  slide also drops the flatness check and logs `CPU_SLIDE_STEPS steps= copy= full= unproven=`
  (`unproven` > 0 on a live slide means the body under the content was not one flat colour).
- Memory: the copy is at most the visible body × 4 B (a 1100×590 launcher at 1.5 ≈ 5.8 MB), only
  while sliding, uncharged like U3b's plane copy.
- Tests: `slide_frames_over_flat_art_copy_last_frame_and_equal_a_full_compose` (bottom and right
  edges, open and close, s1 and s1.5, a content edit mid-slide, freed at the end),
  `slide_frames_over_striped_art_compose_fully`; release timing `cpu_slide_step_paint_time`.
- Release timing (laptop, a 35-frame open over flat art, per-frame compose p50 copy vs full):
  launcher 1164×654 at 1 0.64 vs 0.91 ms, 1746×981 at 1.5 1.84 vs 2.69 ms; control centre
  504×1080 at 1 0.50 vs 0.67 ms, 756×1620 at 1.5 1.89 vs 2.05 ms; p95 (the first frames) 5.5-8.8
  vs 6.2-10.0 ms. Only the render call holding the flat region copies, and a later small damage
  rect of the same frame replaces the copy, so few frames copy (12-28 of 35).
- B0442b: the saved copy stays when a later damage rect of the frame (or the next frame) is
  smaller, so the larger copy keeps serving (its own pose stays exact). `CPU_SLIDE_STEPS` appends
  why each full compose over a flat region had no copy: `why_first` (none saved), `why_key` (layer
  key changed), `why_colour` (flat colour changed), `why_off` (damage off the flat region),
  `why_short` (damage the copy does not reach). Test: `a_later_smaller_damage_rect_keeps_the_larger_slide_copy`.
- B0544: a full-depth slide (the content riding the growing edge of a fill body grown out of its
  frame with fillet parts, no art) copied only inside the posed body inset 48 px on every side, the
  band an art body's growing edge needs (`EDGE_INSIDE`); a fill has none. So 35-60 % of each damage
  rect composed every call, full-width bands through the fill's masked repair (2-3.5 ns/px, the copy
  0.07). A fill's flat region is now its rect less its radius along the slide, inside the posed body
  past a neighbour's 4 px pad (a fillet's), found at the body's middle so it copies from its first
  frames (else the 48 px inset, as for art); and the damage composes around that region apart from
  the region's own uncopied rows, the slide's ends spanning only the copied rect across it, so a
  joined end inside the fill paints directly (art still splits only around the copy). A later body
  item's reach pads by its antialiasing and half its border or stroke, as `paint_items` does.
  Pixels equal one whole compose of each damage rect (the tests' reference turns the flat region
  off). Bench (the downstream's frame-cost bench on its main, 4 panels open+close, frames × total
  p50, release, a build host): pinned 352-373 ms, B0544 243-244 ms; paint p50 per frame dashboard
  1.59-1.65 → 0.97-1.02 ms open, 0.92 → 0.61-0.62 close; launcher 2.44-2.51 → 1.22-1.26 open,
  1.00-1.04 → 0.63-0.64 close; control 1.32-1.35 → 0.93-0.94 open, 0.69-0.70 → 0.72-0.73 close;
  calendar 0.19 → 0.25-0.26 open, 0.12-0.13 → 0.16-0.19 close (owed share unchanged: 1.46-1.49
  open, 0.24-0.38 close). The calendar, a small fill, is slower: its small damage rects split into
  pieces that each pay the guard below. What remains is the edge bands (the leading edge with its
  corners, the sides): each piece goes through the fill's repair scratch with its curve guard
  (radius × scale + 4 px on every side, 3-10 × a thin band's own area). Test:
  `a_full_depth_fill_slide_copies_after_its_first_frame_and_equals_a_full_compose`.
- B0548: a rounded fill's repair scratch no longer pads every side by radius × scale + border + 4
  px. tiny-skia rasterises a curve the scratch's edge cuts otherwise than a whole one, but cuts an
  axis-aligned line exactly, so the scratch takes in each corner box (the arc plus the item's pad,
  half the border and 2 px) that reaches the clip, and nothing else; a long clip that a corner box
  widens splits at the corners' rows (a tall clip) or columns (a wide one), so its straight part
  pays no guard. A side band of a slide is then its own width (plus a corner box at each end), and
  the leading band its own rows. Every caller of `paint_items` gains (`paint_slide`'s pieces, plane
  bands, partial repairs). Pixels equal the old guard's: the B0442 and B0544 slide tests' references
  compose each damage rect whole with the old guard (`RepairScratch::old_guard`). A bordered fill
  keeps the old guard: tiny-skia strokes a border into quads whose end tangents are only nearly
  axis-aligned, a clipped scratch chops them at their x extrema, and the chop's f32 rounding moves
  with the scratch's origin, so the corner-only scratch flipped a border pixel on a subpixel tie in
  the partial-repair corpus
  (`partial_repairs_match_full_pixels_with_opaque_background_corners_clip_and_alpha`, scale 1.25,
  offset (0.5, -0.25)), where the old guard's scratch starts at the canvas edge as a full paint
  does. The B0544 test also counts the scratch: the same unbordered pieces took over twice the
  pixels with the old guard, a bordered one the same. Bench (the downstream shell's frame-cost
  bench, release, against Bead 59918bef and 7584b662, 5 interleaved runs of each on a guarded quiet
  host; total p50 per frame, the runs' median, 59918bef → 7584b662): dashboard 1.41 → 0.69 ms open
  (0.49), 0.91 → 0.40 close (0.44); launcher 1.76 → 0.84 open (0.48), 0.94 → 0.39 close (0.42);
  control 1.68 → 0.95 open (0.57), 1.34 → 0.81 close (0.60); calendar 0.37 → 0.15 open (0.39),
  0.24 → 0.10 close (0.41); frames × total p50 over the 8 slides 372.5 → 186.1 ms (0.50), each
  run within 0.6 % of the median. Paint is 94-99 % of a frame and prepare under 0.02 ms in both.
  7584b662 is the whole batch since the pin (B0548, B0559, B0569, B0574, B0576 and 16 more), not
  B0548 alone.
- B0559: a polyline shares the arc's padded-bounds test in `paint_items` (it paints only inside its
  rect, its points inset by half its stroke, and its antialiasing), so a damage piece it misses no
  longer rasterises it into a scratch and draws it through the strip mask; a slide body's
  growing-edge polylines were painted in every one of a frame's 4-6 pieces. Test:
  `a_damage_piece_away_from_a_polyline_paints_only_its_fill`. Bench: in the B0548 result above.
- B0559: `paint_items` makes its strip mask (surface width × damage height, zeroed) only for the
  first item that draws through it (an arc, a polyline, a fill painted on the whole canvas), not on
  every call: a direct fill needs none and a fill's repair has its own scratch mask, so a slide's
  fill-only pieces no longer allocate it. Same test (`strip_masks`). Bench: in the B0548 result
  above.
- B0569: the slide copy is kept in layer space (the layer's size, valid inside one rect of layer
  px, since the composite over a flat colour does not depend on the pose), so a call restores what
  the copy holds of its flat region and saves only the pieces it composed, the exposed band,
  instead of saving the whole region back from SHM every open frame (about 3.7 MB a frame for a
  750×1311 px body, now 0.1-0.3 MB), and a slide that turns back saves nothing; `CPU_SLIDE_STEPS`
  appends `layer_builds`, `layer_repairs`, `layer_adoptions`, `restore_px` and `save_px`. Test:
  `an_open_slide_saves_each_flat_pixel_once`. Bench: pending.
- B0574: an opaque `Primitive::Rounded` fill stores the larger band its path covers 255 (between
  the corners' columns or their rows, rounded inward) straight into the target and sends only the
  rest through tiny-skia's masked fill (the mask is zero over the band, then 255 again), because
  under a mask tiny-skia drops its memset and ran mask, load, source-over and store per pixel for
  the colour's own bytes, in a layer flatten (an all-255 strip mask; rounded fills were 37 % of the
  main thread's flatten builds) and in every damage piece, so a 750×1311 px body with 24 px corners
  stores 947 k of its 983 k pixels directly, with pixels equal to the masked fill
  (`an_opaque_fill_stores_its_interior_directly_and_paints_the_same_pixels`; bench pending).
- B0576: the slide layer keeps each row's runs (clear, opaque, else mixed; a run under 32 px is
  mixed), scanned across what the first frame to blend the row shows of it, until its pixels change
  (a flatten, an adoption, the hold's or a mid-slide repair), so what a slide composes again every
  frame (the edge bands and side margins around its flat region, roughly 50-90 k of a 750×1311 px
  layer's px an open frame, and a thin body's whole frames) copies and skips those runs without
  scanning their alpha again, at most `2 × width / 32 + 3` runs a row (1/8 of its bytes) and with
  pixels equal to the scan (`row_runs_blend_the_same_pixels_as_the_scan`,
  `a_slide_layer_keeps_its_row_runs_until_its_pixels_change`); worth at most ~3 % of a slide frame,
  bench pending.
- B0584: a borderless opaque fill's piece clear of its corners (a slide's side strip or end band)
  stores the 255 band that reaches one of its ends straight into the target and sends tiny-skia
  only the edge band beside it, in a scratch moved by whole px that is taken only where every path
  point near it lands there exactly in f32, so tiny-skia no longer runs its masked pipeline over
  the band (39 % of the body fill, the fill 46 % of a control-centre open frame in B0580's profile)
  and a 12 × 120 px strip piece rasterises 3 × 120, with the pixels from before
  (`a_body_piece_clear_of_its_corners_rasterises_only_its_edge_band`,
  `slide_body_pieces_paint_the_pixels_from_before`: 64 sub-pixel offsets × scales 1-2).
- B0584: a slide layer row is first split exactly, into opaque, clear and partial runs of any
  length, and keeps the B0576 split only where that breaks the run bound, so its partial runs
  blend without `blend_row` rescanning them (~35 % of the 17 % `blend_over` took of a control-centre
  open frame in B0580's profile), with the scan's pixels at any opacity
  (`row_runs_blend_the_same_pixels_as_the_scan`).
- B0584: a slide call draws each polyline once into its own charged raster for all its pieces, and
  a polyline blends its raster over its clip with the B0202 integer source-over instead of
  `draw_pixmap` through the strip mask, which no polyline makes any more, so the fillets' 16 % of a
  control-centre open frame in B0580's profile (rasterise 8 %, composite 4.4 %, mask 2.6 %) is paid
  once per call over only their overlap, with the pixels from before
  (`slide_frames_paint_the_pixels_from_before_b0584`, `slide_body_pieces_paint_the_pixels_from_before`,
  `a_damage_piece_away_from_a_polyline_paints_only_its_fill`: `strip_masks` 0).
- B0584: a borderless fill's tall piece clear of its corners, whose rows already hold the same
  pixels (the cleared slide body), paints its first row through tiny-skia and copies it down, since
  only the vertical sides cross it and every row has the same coverage (no blend math of its own),
  so a 120-row side strip rasterises 3 px instead of 360 after the crop (B0580 estimated a strip
  fast path at about −27 % of a control-centre open bench frame), with the pixels from before
  (`a_body_piece_clear_of_its_corners_rasterises_only_its_edge_band`,
  `slide_body_pieces_paint_the_pixels_from_before`, `slide_frames_paint_the_pixels_from_before_b0584`).
- B0592: a fill's long repair piece splits at its corners' rows (columns) wherever it reaches them,
  not only where a corner box widens it, because a control-centre slide's side strip is wider than
  its leading corner's box and reaches that corner's rows (the body is joined only above and on the
  right), so it never split, missed both B0584 paths and kept its body fill at 29-39 % of a
  control-centre bench frame in B0588's profile (12-17 % in the dashboard's and launcher's, whose
  narrower strips split); its straight part now takes the crop and row copy, so a 16 × 155 px strip
  into a corner's rows rasterises 195 px instead of 2592 and a six-frame control-centre-sized
  opening's repairs (with its layer) 69983 px instead of 162020, with the pixels from before
  (`a_control_slide_side_strip_takes_the_crop_and_the_row_copy` at 732 × 1206 px and 1.5,
  `a_body_piece_clear_of_its_corners_rasterises_only_its_edge_band`,
  `slide_body_pieces_paint_the_pixels_from_before`); bench pending.
- B0602: an opaque fill's B0574 band is cut out of its path (as tiny-skia maps it) as a reversed
  contour at whole px, so tiny-skia sends no span across it instead of walking each 16-px chunk of
  it under the zero mask, which full-damage fills (a rescale, a first paint) paid in full because
  they never reach B0584's crop and row copy; outside the band each sub-scanline keeps its winding
  and span ends, so the pixels are those from before
  (`a_fill_with_its_hole_cut_out_paints_the_pixels_from_before`, up to a 2880 × 1800 body), and
  in fp profiles beside a training a hello-window rescale frame fell from 50.4 to 26.8 Mcycles
  (−47 %) and a kit-gallery one from 118.6 to 82.2 (−31 %).
- B0605: a CPU panel whose named body resizes at rest (a status peek growing or shrinking) no
  longer builds an edge template per bake, since no frame posed at rest draws an edge band: the
  worker hands off none for a bake at rest (its open slide finished, no visibility change since)
  whose body moved while a newer bake is armed, the presenter adopts a frame's templates as one
  set and builds nothing on adopt (a reveal pose of a frame without them builds its own once, in
  its first pose: about 1 Mcycle on the UI thread for a close that starts mid-resize), and
  `ensure_edge` skips a body shorter than 2 × `EDGE_MIN_REVEALED`, which no reveal pose reads.
  Adopting used to append each new key and never evict, so a presenter held one template per
  resize bake (6 after 6 bakes in the test, now at most 2). The pixels are those from before
  (`a_body_resizing_at_rest_builds_no_edge_per_bake_and_paints_the_same`), and in fp profiles
  beside a training the worker's `ensure_edge` fell from 1.30 to 0.05 Mcycles a frame in a
  bar-with-panels status grow (−16 % of the phase) and from 0.85 to 0 in a shrink (−14 %), with
  none moved to the UI thread.
- B0605: `pixel_difference` compares a replaced raster's rows as byte slices and scans a row that
  differs texel by texel only where it can widen the bounds, instead of a per-texel closure over
  the union extent, with the old scan's damage
  (`pixel_difference_by_rows_finds_the_damage_of_the_texel_scan`, that scan kept as `B0584_OFF`
  128). In the same profiles it fell from 1.88 to 0.60 Mcycles a frame in a status grow (−16 % of
  the phase) and from 1.05 to 0.27 in a shrink (−13 %); the rest is the rows' memcmp. With the
  edge change, status grow went from 7.75 to 5.14 Mcycles a frame (−34 %) and shrink from 5.93
  to 4.37 (−26 %).
- Later: U3b's plane band path can take `flat_colour` for a host's art body too.
- B0450 (parked, reverted): carrying unchanged primitives' prepared items and rasters across
  frames cut a pulse tick's re-prepares (63 of 63 to 10 or fewer) but bought no measurable reopen
  or at-rest CPU on the rig, and it turned an open slide's copy steps into full composes (copy
  21-23 / full 13-16 to 3 / 32-34). A retry must keep the slide copy. Open lead: a pulse already
  running during a slide costs about 4-5 times more per tick at rest afterwards (72-81 vs 14-17
  ms/s) than one started after the slide settles.

### A closed panel bakes at its draw scale (B0451)
- Cause: `transaction_scales(true)` took the configured panel surfaces, then bar surfaces on the
  panel's output, else 1. A panel process without a bar (an app's sidebar) baked every scene staged
  while closed, parked or reopening before its configure at 1, so the scene had no frame for the 1.5
  it draws at. A reopen then waited at the scale gate (`scale_relayout_pending`) with nothing left to
  re-stage it (a missed open); when it did draw, main could not take the worker frame and prepared
  each slide pose itself, rastering the host's per-pose reveal art every frame (PANEL_SLIDE
  `main_builds` about one per frame, prepare 11-12 ms; the plain-fill fallback shows none).
- Fix: the app keeps the panel surface's last scale and output (`panel_scale`, from the preferred and
  integer scale events, kept when the surface goes); `bake_scales` takes it after configured and bar
  surfaces, before 1.
- Tests: `a_panel_without_a_configured_surface_or_bar_bakes_at_its_last_surface_scale`;
  `a_host_art_slide_builds_on_main_only_without_a_worker_frame_at_its_scale` (a host-shaped art panel
  over a scroll list: 0 main builds per pose with a frame at its scale, one or more without).
- Memory: a closed or parked panel's stagings bake at its draw scale instead of 1.
- Not done: configure re-staging a gated scene that lacks its scale (stagings now carry it).

### Bound Arc angles (B0448)

A numeric `ui.bind` on `ui.Arc` `start_angle` or `sweep_angle` is a patch slot like bound text: a store change rewrites the Arc primitive's angle with zero Luau runs and one patch hit, and equals a full layout at that value. A value outside -360..360 (or NaN) misses the patch, so the relayout reports the literal's error.

### Pose-only frames skip proven re-checks (B0459)

A markup cache hit skips re-resolving its recorded reads, windows and bound targets when the stores are the very same snapshot (`Stores::snapshot`, weak identity, never the revision counter), the viewport and reduced motion are unchanged; width dependencies stay checked because they also read font state. `Script::resolve` fails fast on a name that is neither a store nor a computed value (no span, no Lua), so `panel.leave_delay` and `panel.close_on_leave` cost nothing on hosts that omit them.

B0573: the `worker_scene` trace line ends with `same_frame=<bool>` (the bake's frame key equals the previous bake's, so the stage was a visual no-op) and `stage=<UiEvent kind>` (the event that started the stage, `event_kind`, formatted only under `BEAD_FRAME_TRACE`).

B0578: a press or release that changes only `bead.pressed`, with no node hovered (so no press pose can start), no binding reading it, no motion before or after, and no scroll feedback, graph, error banner, staged scene or uncommitted viewport, keeps its stores and stages no frame, as an unchanged hover does: no bake, Ack, accepted packet or surface commit (the settled packet still carries the host's mirror). In the bench pass before it these were most empty press frames: hello-status 40 of 60, hello-bar 16 of 24 and part of tutorial-bar's 24 of 35. The first pointer press (which turns `bead.focus_visible` off), presses on a focusable control without a press style and equal hover patches still paint: proving those unchanged needs the pose and patch state inside `Generation`.

B0583: a hover or press that moves only `bead.hovered` and `bead.pressed` also stages no frame when `Generation::hover_inert` proves it invisible: no reveal group or press pose holds the old or new hover target and, when the target moves, the screen still shows the materialized cache's patch (no full layout and no computed value reading `bead.hovered` since the last commit), neither target has a hover style and no binding reads `bead.hovered`; this drops equal hover patches (bar-with-panels hover-bar: 5 of its 6 frames were empty in the bench pass) and repeat presses and releases on a hovered focusable control without a press style, while a hover style, pose, binding or rebuild still paints.

B0583 fix: a computed value too big for its 8 MiB cache budget keeps no store reads, so from then on the generation counts every store as read by the view: `model_affects_view` (and with it the B0578 press check) and `hover_inert` report that the view is affected, and no hover, press or model frame is skipped for that generation.

B0601: a patch shares the patch cache's node list (one `Rc`) with the staged and committed scene and copies it only where it writes a node: a bound text's label, a bound size, or a translate, scale or scroll placement. In kit-gallery (perf `cycles:u`, 4 interleaved pairs) node copies fell from 2.8 % of the hover and 2.5 % of the press phase to none, and `Cached::patch` from 0.68 to 0.56 Mc per hover frame and from 0.77 to 0.47 Mc per press frame.

B0601 (layer ids): a scene layer's `id` and `parent` are a `LayerId` (one shared `Arc<str>`), so cloning or dropping a scene no longer copies or frees each layer's strings. In kit-gallery (perf `cycles:u`, 4 interleaved pairs over the node-sharing commit) layer clones and drops fell from 10.0 % to 2.3 % of the hover phase and from 12.9 % to 2.5 % of the press phase, and the cycles per frame by 8.6 % (hover) and 12.2 % (press).

B0607: `set_shape` on the cursor device goes out only when its (serial, shape) pair differs from the last one sent (`cursor_shape_due`, cleared on a new device and on any pointer Leave), so a hover that keeps its shape no longer costs a request and a flush per motion event (kit hover 7.7-9.3 % of cycles in `set_shape`, bars 1.4-1.5 %).

B0608: a rounded fill piece whose repair scratch is over budget, with a translucent fill and border and at most an eighth of the clip's area of its padded bounds past the clip, paints without the full-canvas mask (tiny-skia blends a translucent paint unmasked as through a 255 mask) and puts back the px it drew past the clip from a copy, with the pixels from before (`an_over_budget_translucent_fill_paints_the_pixels_from_before`, against the masked paint); in graph-demo (perf `cycles:u`, 4 interleaved pairs beside a training) the mask stages fell from 15 % of the pan phase to 0.1 % and the cycles per frame by 12.6 % (pan) and 7.9 % (zoom).

B0608 (dropped): taking each layer's children by layer position in one pass instead of a map by id per prepare, with item ids built in one reused buffer, removed 69 % (press) and 53 % (hover) of those lines' kit-gallery cycles but cut the frames by only 5.0 % and 3.1 % with overlapping pair ranges, short of its bar; the larger piece left there is `retained_node`'s two node-map lookups by id (about 6 % of press and hover, mostly memcmp).

B0610: before the clear, `dead_rect` takes the largest rect that an opaque rounded fill later in the same paint call (no raster, not culled) stores whatever lies there (the larger `fill_covers` band of the inset fill, cut to its paint clip and checked with `fill_covers`), and neither the clear nor the first-paint raster copy writes it, while B0584's row copy compares rows beside it up to that fill (`a_write_under_a_later_opaque_fill_is_skipped_with_the_pixels_from_before`, byte-equal to the paint without the skip over garbage). In bar-with-panels the side panel's open and close fell 21.9 % and 22.6 % in cycles (perf `cycles:u`, 4 interleaved pairs; the stretched shadow's gather 0.34 to 0.13 Mcycles a frame) and 12.1 % and 17.2 % in quiet-host wall ms a frame; rescales lose tree-paint memset (hello-window 4.8 to 3.1 Mcycles a frame) but their wall time moved only -5.6 to +2.9 %, mostly within run spread, and deduping the stretched gather's repeated rows gained nothing on top (+0.5 %, +3.3 %) and was dropped.

B0615: a translucent borderless rounded fill's piece clear of its corners, whose B0584 band lands as before and holds one colour d (each band row checked as it is stored, the rows stored put back at the first px off d), stores tiny-skia's own blend of its paint over a 1 × 1 d there instead of rasterising the band, as tiny-skia blends each band px from the paint and that px alone (`a_translucent_fill_over_one_colour_stores_its_blend_with_the_pixels_from_before`, byte-equal to the paint without it through the scratch, over budget and under B0610's skipped clear). In graph-demo, whose canvas card lies over the opaque surface, the card's over-budget `fill_path` fell from 34.4 % of the pan phase to 0 and the cycles per frame by 29.1 % (pan), 14.4 % (zoom), 14.4 % (hover) and 4.6 % (select) (perf `cycles:u`, 4 interleaved pairs); kit-gallery's hover moved -1.0 %, within run spread.
