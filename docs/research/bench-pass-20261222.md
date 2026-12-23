# Benchmark pass 2: allocations per frame before and after the 22 Dec push (2026-12-22)

Measurement only. BEFORE is `59918bef`, AFTER is `90e86fb2` (B0491, B0558, B0560-B0566, B0568-B0573). Every runnable example ran scripted at 120 Hz, and no product code changed. This is the deterministic half: frames, allocations, damage and stage-span counts. The timing half (burst gaps, >12 ms, CPU per frame, prepare/paint) waits until the host is quiet. Its rig is built and runs with one command.

## Method, and what changed since the 2026-11-14 pass

- **Rig.** The same shape as the first pass: release `bead run <example>` (minimal-shell runs its own host binary) in a private headless sway with one 1920x1080@120 Hz output, the pixman compositor and the Bead CPU renderer. The prebuilt CI image ran in a 4-CPU, 6 GiB container. Deltas: sway is 1.12 (it was 1.9) and the container has 4 CPUs (it had 6). Windows tile to 1916x1053 under a 25 px sway title bar. The image has no icon font, so kit icons fall back to letters in both builds. Services the container lacks (audio, battery, media, power, any bus) are unavailable, and their buttons do nothing.
- **Script.** The first rig was not kept, so this script is new. It has the same kinds of input, but absolute numbers do not compare with the first pass; only BEFORE vs AFTER does. The pointer is a private `zwlr_virtual_pointer_v1` at 125 Hz. Keys go through one `wtype` call per key, with a long-lived virtual keyboard on the seat from the start; without that keyboard the window never received the keys. Windows get a hover sweep, 10 presses and 18 keys (12 typed, 6 BackSpace). graph-demo gets hover, select (8 nodes), zoom (20 wheel steps in, 20 out) and pan (two 80-step drags). kit-gallery gets a hover sweep and presses on 22 controls. Each bar gets a hover sweep and presses across the bar. In bar-with-panels each panel opens, is hovered and closes twice. Calendar and volume open from their bar buttons and close with their Close buttons, because Escape does not reach a layer panel. Status adds More/Less pressed with the pointer, which fixes a gap in the first pass. The side docks open when the pointer rests on their lips (new since the first pass) and close when it leaves. Each phase ends with 0.6-0.8 s of settle. Every script ends with a sweep over an area with no hover effect, 10 s idle, and a scale change 1 → 1.5 → 1 as the positive control. Every run passed its self-check: the driver finished, every frame line carries the allocation fields, the totals stream is present, there is no `UI_ERROR`, and the scale change produced frames.
- **Builds.** Each commit has a *base* build and a *count* build. *Count* adds a bench-only patch that is not committed. It has a counting global allocator, where alloc, alloc_zeroed and realloc each count as one allocation and realloc counts its new size. It appends cumulative counters for the printing thread and for the process to `UI_FRAME` and `WINDOW_FRAME`, and it streams the process totals at 10 Hz.
- **Metrics.** *Thread* is the render-loop thread that prints the frame line. Its allocations per frame are the counter deltas between that thread's frame lines, summed over the phase and divided by the frames whose previous frame lies inside the script. *Process* is the 10 Hz totals stream, read at the last sample before each phase edge. That gives phases without frames process numbers now. KiB/frame is process-wide. "Empty" frames carry no damage.
- **Runs.** The count build ran 2 runs per example and commit. They are pooled, and frames are given per run. A third count run set `BEAD_PROFILE_INPUT`; its span counts form the span table, and its allocations are not used. Inside each example's container the order was BEFORE, AFTER, BEFORE-profile, AFTER-profile, AFTER, BEFORE.

## Results: count builds, 2 runs pooled, BEFORE → AFTER (each % is the change in that column; in the allocation column, of process allocations per frame)

| example | phase | frames (empty) | allocs/frame thread/process | KiB/frame | damage kpx/frame |
|---|---|---|---|---|---|
| graph-demo | hover | 94 (0) → 92 (0) | 145/686 → 127/597 (-13 %) | 2045 → 330 (-84 %) | 1032.2 → 1016.1 |
| graph-demo | select | 40 (0) → 44 (0) | 136/632 → 111/521 (-18 %) | 2166 → 342 (-84 %) | 1155.9 → 1150.8 |
| graph-demo | zoom | 32 (0) → 34 (0) | 109/306 → 97/251 (-18 %) | 2288 → 337 (-85 %) | 1785.2 → 1793.2 |
| graph-demo | pan | 37 (0) → 34 (0) | 111/260 → 105/226 (-13 %) | 1871 → 43 (-98 %) | 1876.9 → 1876.9 |
| graph-demo | hover-nochange | 0 → 0 | no frames; process 4929 → 5163 allocs per run (+5 %) | – | – |
| kit-gallery | hover | 304 (0) → 305 (0) | 2759/8545 → 2000/6989 (-18 %) | 1194 → 895 (-25 %) | 2.9 → 2.9 |
| kit-gallery | press | 523 (0) → 524 (0) | 2408/6765 → 1755/5879 (-13 %) | 1026 → 825 (-20 %) | 6.5 → 6.5 |
| kit-gallery | hover-nochange | 0 → 0 | no frames; process 27622 → 27967 allocs per run (+1 %) | – | – |
| bar-with-panels | hover-bar | 6 (5) → 6 (5) | 362/2003 → 341/1980 (-1 %) | 112 → 103 (-8 %) | 11.5 → 11.5 |
| bar-with-panels | calendar-open | 20 (12) → 20 (12) | 281/773 → 248/692 (-11 %) | 304 → 288 (-5 %) | 10.5 → 10.5 |
| bar-with-panels | calendar-hover | 10 (6) → 10 (6) | 608/1026 → 612/960 (-6 %) | 104 → 89 (-14 %) | 13.2 → 13.2 |
| bar-with-panels | calendar-close | 14 (12) → 14 (12) | 255/442 → 234/402 (-9 %) | 91 → 82 (-9 %) | 9.9 → 9.5 |
| bar-with-panels | volume-open | 12 (8) → 12 (8) | 425/1181 → 377/1063 (-10 %) | 487 → 467 (-4 %) | 17.6 → 17.6 |
| bar-with-panels | volume-hover | 10 (8) → 10 (8) | 628/1040 → 608/1008 (-3 %) | 97 → 90 (-8 %) | 13.8 → 13.8 |
| bar-with-panels | volume-close | 14 (12) → 14 (10) | 266/410 → 244/365 (-11 %) | 93 → 85 (-8 %) | 9.9 → 15.1 |
| bar-with-panels | status-open | 70 (8) → 69 (8) | 278/439 → 281/432 (-2 %) | 734 → 645 (-12 %) | 40.4 → 40.3 |
| bar-with-panels | status-hover | 10 (8) → 12 (8) | 514/1074 → 493/977 (-9 %) | 97 → 128 (+32 %) | 13.8 → 15.0 |
| bar-with-panels | status-grow | 60 (10) → 60 (10) | 284/1213 → 256/1152 (-5 %) | 1930 → 1713 (-11 %) | 101.5 → 101.7 |
| bar-with-panels | status-shrink | 65 (15) → 64 (15) | 247/1130 → 227/1039 (-8 %) | 1125 → 1030 (-8 %) | 63.2 → 63.0 |
| bar-with-panels | status-close | 70 (20) → 70 (22) | 206/272 → 208/265 (-3 %) | 422 → 337 (-20 %) | 33.2 → 32.7 |
| bar-with-panels | side-right-open | 68 (4) → 68 (4) | 195/319 → 193/307 (-4 %) | 573 → 306 (-47 %) | 99.8 → 99.9 |
| bar-with-panels | side-right-hover | 0 → 0 | no frames; process 7937 → 8107 allocs per run (+2 %) | – | – |
| bar-with-panels | side-right-close | 62 (12) → 60 (12) | 237/155 → 244/157 (+1 %) | 161 → 57 (-65 %) | 95.3 → 94.5 |
| bar-with-panels | side-left-open | 72 (6) → 72 (6) | 252/375 → 250/364 (-3 %) | 653 → 439 (-33 %) | 40.1 → 40.3 |
| bar-with-panels | side-left-hover | 0 → 0 | no frames; process 7572 → 7737 allocs per run (+2 %) | – | – |
| bar-with-panels | side-left-close | 62 (12) → 61 (12) | 250/208 → 278/198 (-5 %) | 322 → 148 (-54 %) | 31.7 → 31.8 |
| bar-with-panels | hover-nochange | 0 → 0 | no frames; process 3982 → 4045 allocs per run (+2 %) | – | – |
| hello-status | hover | 0 → 0 | no frames; process 15794 → 16115 allocs per run (+2 %) | – | – |
| hello-status | press | 60 (40) → 60 (40) | 434/826 → 399/743 (-10 %) | 129 → 111 (-15 %) | 47.0 → 48.6 |
| hello-status | hover-nochange | 0 → 0 | no frames; process 11529 → 11764 allocs per run (+2 %) | – | – |
| tutorial-bar | hover | 3 (2) → 3 (2) | 468/3004 → 452/3009 (+0 %) | 176 → 168 (-5 %) | 23.0 → 23.0 |
| tutorial-bar | press | 35 (24) → 36 (24) | 820/1217 → 789/1177 (-3 %) | 93 → 84 (-10 %) | 21.7 → 21.4 |
| tutorial-bar | hover-nochange | 0 → 0 | no frames; process 5008 → 5108 allocs per run (+2 %) | – | – |
| hello-bar | hover | 0 → 0 | no frames; process 7908 → 8069 allocs per run (+2 %) | – | – |
| hello-bar | press | 24 (16) → 24 (16) | 355/817 → 343/803 (-2 %) | 67 → 63 (-6 %) | 23.0 → 23.0 |
| hello-bar | hover-nochange | 0 → 0 | no frames; process 12266 → 12516 allocs per run (+2 %) | – | – |
| hello-window | hover | 0 → 0 | no frames; process 12690 → 12744 allocs per run (+0 %) | – | – |
| hello-window | press | 10 (0) → 10 (0) | 175/1012 → 122/861 (-15 %) | 510 → 457 (-10 %) | 0.1 → 0.1 |
| hello-window | type | 17 (0) → 17 (0) | 146/418 → 107/357 (-15 %) | 269 → 234 (-13 %) | 0.2 → 0.2 |
| hello-window | hover-nochange | 0 → 0 | no frames; process 8363 → 8661 allocs per run (+4 %) | – | – |
| minimal-shell | hover | 0 → 0 | no frames; process 12992 → 13008 allocs per run (+0 %) | – | – |
| minimal-shell | press | 10 (0) → 10 (0) | 198/1109 → 138/944 (-15 %) | 533 → 496 (-7 %) | 0.1 → 0.1 |
| minimal-shell | type | 17 (0) → 17 (0) | 177/563 → 133/493 (-12 %) | 553 → 427 (-23 %) | 5.5 → 5.5 |
| minimal-shell | hover-nochange | 0 → 0 | no frames; process 8363 → 8662 allocs per run (+4 %) | – | – |
| all examples | idle 10 s | 0 → 0 | process 0-2 allocations per 10 s; hello-status and tutorial-bar 42 (service retries without a bus), the same before and after | – | – |
| all examples | scale 1 → 1.5 → 1 | 4-10 per run, same before and after | positive control, not a metric | – | – |

Frames, empty frames and damage do not change. The ±2-frame differences (status hover, volume close) come from minute ticks of the bar clock: one AFTER run had a tick inside status hover, which is all of its +32 % KiB/frame.

### Stage spans (the `BEAD_PROFILE_INPUT` run, one per build, BEFORE → AFTER; a single number means equal)

| example | phase | frames | worker | markup | bake | view_ir | raster | present_prepare | shadow_raster | reveal_art_raster | slide_* | all spans |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| graph-demo | hover | 86 → 94 | 483 → 499 | 86 → 94 | 86 → 94 | 0 | 92 → 104 | 0 | 0 | 0 | 0 | 2055 → 2196 |
| graph-demo | select | 40 → 46 | 107 → 127 | 40 → 45 | 40 → 45 | 0 | 57 → 63 | 0 | 0 | 0 | 0 | 774 → 885 |
| graph-demo | zoom | 31 → 36 | 38 → 42 | 2 → 4 | 32 → 37 | 0 | 3 → 5 | 0 | 0 | 0 | 0 | 356 → 420 |
| graph-demo | pan | 38 | 41 → 40 | 0 | 36 | 0 | 0 | 0 | 0 | 0 | 0 | 420 → 418 |
| kit-gallery | hover | 298 → 306 | 2822 → 2819 | 378 → 384 | 378 → 384 | 11 | 266 → 277 | 0 | 0 | 0 | 0 | 40007 → 41152 |
| kit-gallery | press | 524 | 857 → 856 | 589 → 592 | 589 → 592 | 18 | 753 → 764 | 0 | 0 | 0 | 0 | 93329 → 93026 |
| bar-with-panels | calendar-open | 18 → 20 | 35 → 36 | 25 | 25 | 2 | 12 | 39 | 0 | 0 | 0 | 562 → 622 |
| bar-with-panels | volume-open | 12 → 13 | 32 → 33 | 20 → 21 | 20 → 21 | 2 → 3 | 6 → 7 | 36 → 37 | 0 | 0 | 0 | 370 → 397 |
| bar-with-panels | status-open | 68 → 70 | 30 | 22 | 22 | 6 | 10 | 91 → 93 | 71 → 72 | 67 → 68 | 4 → 325 | 1812 → 2160 |
| bar-with-panels | status-grow | 60 | 60 | 81 → 95 | 58 | 81 → 95 | 86 | 58 | 96 | 0 | 0 | 1681 → 1721 |
| bar-with-panels | status-shrink | 64 | 66 | 96 → 100 | 62 | 92 → 96 | 84 | 62 | 96 | 0 | 0 | 1808 → 1828 |
| bar-with-panels | status-close | 69 → 70 | 42 | 16 | 16 | 0 | 0 | 71 → 72 | 47 → 48 | 47 → 48 | 2 → 258 | 1565 → 1834 |
| bar-with-panels | side-right-open | 68 | 24 | 22 | 22 | 2 | 8 | 94 | 0 | 0 | 0 | 1132 |
| bar-with-panels | side-left-open | 74 → 73 | 26 → 24 | 24 → 22 | 24 → 22 | 3 → 2 | 10 → 8 | 101 → 100 | 30 → 31 | 26 → 27 | 4 → 318 | 1859 → 2108 |
| bar-with-panels | side-left-close | 60 → 62 | 10 → 14 | 6 | 6 | 0 | 0 | 62 → 64 | 5 → 6 | 5 → 6 | 2 → 234 | 1171 → 1432 |
| hello-status | press | 60 | 402 → 392 | 40 | 40 | 0 | 0 | 60 | 0 | 0 | 0 | 2284 → 2264 |
| tutorial-bar | press | 35 | 619 → 631 | 24 → 25 | 23 → 24 | 0 | 0 | 34 → 35 | 0 | 0 | 0 | 1738 → 1777 |
| hello-bar | press | 24 | 309 | 16 | 16 | 0 | 0 | 24 | 0 | 0 | 0 | 874 |
| hello-window | press | 10 | 49 | 21 | 21 | 10 | 10 | 0 | 0 | 0 | 0 | 220 |
| hello-window | type | 17 | 17 | 17 | 17 | 0 | 16 | 0 | 0 | 0 | 0 | 180 |
| minimal-shell | press | 10 | 51 | 21 | 21 | 10 | 10 | 0 | 0 | 0 | 0 | 234 |
| minimal-shell | type | 17 | 17 | 17 | 17 | 0 | 32 | 0 | 0 | 0 | 0 | 293 |

In the phases not listed, every stage count is within ±7. These are single runs, and minute ticks of the clock are included. With no visual change, only `worker` and `mirror` run, once per pointer event.

## Headline deltas

1. **graph-demo: the per-frame copy of the graph is gone.** KiB per frame falls 84-85 % on hover, select and zoom (2045 → 330 on hover) and 98 % on pan (1871 → 43). Allocations per frame fall 13-18 %. Damage and span counts stay the same, so the work is unchanged but each frame no longer copies the graph. This matches B0564 ("keeps an unchanged graph's copy").
2. **kit-gallery: the window's render loop allocates 27 % less.** Thread allocations per frame go 2759 → 2000 on hover and 2408 → 1755 on press. Process allocations fall 18 % / 13 %, and KiB per frame falls 25 % / 20 %. The span counts (markup, bake, raster) are equal, so each run of the same work allocates less. This is the UI and render batch (B0560-B0566, B0570); this pass does not split it by unit.
3. **Small windows: the same effect.** hello-window and minimal-shell thread allocations per frame fall 25-30 % (press 175 → 122 and 198 → 138; typing 146 → 107 and 177 → 133). Process allocations fall 12-15 %, and KiB per frame falls 7-23 %.
4. **Panel slides allocate a third to two thirds fewer bytes (B0569).** KiB per frame: side-right open 573 → 306 and close 161 → 57; side-left open 653 → 439 and close 322 → 148; status open 734 → 645 and close 422 → 337. Allocation counts there move 5 % or less. The calendar and volume panels, opened and closed by their buttons, have 9-11 % fewer process allocations per frame.
5. **Bars:** presses have 2-10 % fewer process allocations per frame and 6-15 % fewer KiB. Presses that change nothing still commit empty frames, unchanged by this push: hello-status 40 of 60, tutorial-bar 24 of 35, hello-bar 16 of 24. Hover with no visual change commits no frame in any example, before or after.
6. **Not a regression: +1 allocation per pointer event under tracing.** With no visual change, every example's process allocations rise 1-5 %, which is about one per pointer event. B0573 builds a stage label (`event_kind` in `bead-wayland/src/worker.rs`) for every worker event whenever `BEAD_FRAME_TRACE` is set. The bench pays that cost and production does not. Every AFTER number carries it, so the real savings are slightly larger than shown.
7. **Span counts are unchanged.** The push made each stage run cheaper, not rarer. The exceptions are B0569's new `slide_save`/`slide_restore`/`slide_blend` spans (new instrumentation) and status grow, where `markup`, `view_ir` and `layout` ran 81 → 95 times in the single profile run while worker scenes stayed at 60 in every run. A recheck of two more runs per build read 92 and 91 before, 95 and 86 after, so the difference is timing noise. Each run had exactly 2 full Luau evaluations (one per More press, the only rebuild reason logged); the other passes are relayouts of the animated body, and their number follows frame timing on a busy host. Status shrink was the same: 92, 92 and 97 before, 96, 101 and 89 after.

## Not measured yet, and caveats

- **Timing**, meaning burst gaps p50/p95/max, >12 ms, CPU ms per frame, idle CPU and wakeups, and the prepare/paint split. It waits until the host is quiet. The base builds and the script are ready, and one command runs it: 2 runs per example and commit, interleaved, then the same tables with the timing columns.
- The GL/wgpu renderer is not measured (`bead-cli` builds without a GPU renderer). Neither is real-hardware presentation: headless sway answers frame callbacks for buffer-less commits at once.
- Escape does not close a layer panel here, so panels close with their Close buttons. Panel services are inert without their services.
- The 10 Hz totals stream stalled once for 3.5 s, in the scale phase of one AFTER minimal-shell run (3 frames there instead of 4). Reading the last sample before each phase edge keeps that stall out of the other phases. minimal-shell's scale row is the only one it skews.
- The profile run's spans are for attribution only. One run per build cannot show a difference of a few counts.
