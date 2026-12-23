# Benchmark pass 2: allocations per frame before and after the 22 Dec push (2026-12-22)

Measurement only. BEFORE is `59918bef`, AFTER is `90e86fb2` (B0491, B0558, B0560-B0566, B0568-B0573). Every runnable example ran scripted at 120 Hz, and no product code changed. This is the deterministic half: frames, allocations, damage and stage-span counts. The timing half (burst gaps, >12 ms, CPU per frame, prepare/paint) ran on 23 Dec against a later AFTER; see Timing at the end.

## Method, and what changed since the 2026-11-14 pass

- **Rig.** The same shape as the first pass: release `bead run <example>` (minimal-shell runs its own host binary) in a private headless sway with one 1920x1080@120 Hz output, the pixman compositor and the Bead CPU renderer. The prebuilt CI image ran in a 4-CPU, 6 GiB container. Deltas: sway is 1.12 (it was 1.9) and the container has 4 CPUs (it had 6). Windows tile to 1916x1053 under a 25 px sway title bar. The image has no icon font, so kit icons fall back to letters in both builds. Services the container lacks (audio, battery, media, power, any bus) are unavailable, and their buttons do nothing.
- **Script.** The first rig was not kept, so this script is new. It has the same kinds of input, but absolute numbers do not compare with the first pass; only BEFORE vs AFTER does. The pointer is a private `zwlr_virtual_pointer_v1` at 125 Hz. Keys go through one `wtype` call per key, with a long-lived virtual keyboard on the seat from the start; without that keyboard the window never received the keys. Windows get a hover sweep, 10 presses and 18 keys (12 typed, 6 BackSpace). graph-demo gets hover, select (8 nodes), zoom (20 wheel steps in, 20 out) and pan (two 80-step drags). kit-gallery gets a hover sweep and presses on 22 controls. Each bar gets a hover sweep and presses across the bar. In bar-with-panels each panel opens, is hovered and closes twice. Calendar and volume open from their bar buttons and close with their Close buttons (see the Escape caveat under Timing). Status adds More/Less pressed with the pointer, which fixes a gap in the first pass. The side docks open when the pointer rests on their lips (new since the first pass) and close when it leaves. Each phase ends with 0.6-0.8 s of settle. Every script ends with a sweep over an area with no hover effect, 10 s idle, and a scale change 1 → 1.5 → 1 as the positive control. Every run passed its self-check: the driver finished, every frame line carries the allocation fields, the totals stream is present, there is no `UI_ERROR`, and the scale change produced frames.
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

- The GL/wgpu renderer is not measured (`bead-cli` builds without a GPU renderer). Neither is real-hardware presentation: headless sway answers frame callbacks for buffer-less commits at once.
- Panels close with their Close buttons; Escape does close them, see the Escape caveat under Timing. Panel services are inert without their services.
- The 10 Hz totals stream stalled once for 3.5 s, in the scale phase of one AFTER minimal-shell run (3 frames there instead of 4). Reading the last sample before each phase edge keeps that stall out of the other phases. minimal-shell's scale row is the only one it skews.
- The profile run's spans are for attribution only. One run per build cannot show a difference of a few counts.

## Timing (2026-12-23): base builds at 2880x1800, scale 1.5

BEFORE is still `59918bef`. AFTER is `7584b662`: the AFTER of the count half (`90e86fb2`) plus B0574, B0576 and B0577. Both are base builds, with no counting patch. Every number below is BEFORE → AFTER.

- **Size.** One headless output, `2880x1800@120Hz` at scale 1.5 (logical 1920x1200). Everything else is the count half's rig. The script is the same, re-aimed for 1920x1200: graph-demo's node positions, the side-dock lips at mid-height and the status line. The scale control goes 1.5 → 2 → 1.5. A validation run of every example at this size passed the count half's self-checks; every active phase drew frames and every no-change hover drew none.
- **Runs.** 2 runs per example and build, interleaved BEFORE, AFTER, AFTER, BEFORE. Each run got its own 4-CPU, 6 GiB container, each example one heavy-queue job, and every run was wrapped in a guard (see the guard summary). graph-demo got a second interleaved pair, so it has 4 runs per build; its hover frame counts disagreed between the first runs. The runs are pooled.
- **Metrics.**
  - *Burst gaps*: the gaps between consecutive frames of one surface (bar, panel or window) that are under 50 ms. Longer gaps are the script's pauses. Given as p50/p95/max, plus how many of them exceed 12 ms.
  - *CPU ms/frame*: the process CPU clock (every thread, exited ones included), read by the driver at each phase edge, over the phase's frames.
  - *CPU %* and *wakeups/s*: the same CPU over the phase's wall time, and voluntary plus involuntary context switches of every thread seen, per second.
  - *prepare/paint*: the mean per frame of those `split=` stages in `UI_FRAME`. Window frames carry no split.
  - The first 13 runs summed CPU over live threads only. A thread that exited mid-phase took its CPU with it, and one phase went negative. All 13 were rerun with the process clock and are not used.

| example | phase | burst gap p50/p95/max ms | >12 ms | CPU ms/frame | CPU % of wall time, wakeups/s | prepare/paint ms |
|---|---|---|---|---|---|---|
| graph-demo | hover | 34.5/45.3/49.1 → 32.8/42.1/49.9 | 267/269 → 208/209 | 32.77 → 31.66 | 44.47 %, 214/s → 38.12 %, 220/s | window path |
| graph-demo | select | 40.3/43.8/46.7 → 38.8/44.3/49.7 | 58/58 → 65/65 | 39.52 → 38.71 | 26.59 %, 77/s → 26.72 %, 80/s | window path |
| graph-demo | zoom | 41.5/49.9/49.9 → 43.4/49.1/49.8 | 11/11 → 13/13 | 70.77 → 71.57 | 52.90 %, 55/s → 52.87 %, 51/s | window path |
| graph-demo | pan | 35.4/43.1/50.0 → 35.8/45.0/49.8 | 106/106 → 99/99 | 37.12 → 37.54 | 52.49 %, 75/s → 51.86 %, 82/s | window path |
| graph-demo | hover-nochange | – → – | 0/0 → 0/0 | – → – | 1.07 %, 319/s → 1.02 %, 318/s | window path |
| graph-demo | idle | – → – | 0/0 → 0/0 | – → – | 0.00 %, 0/s → 0.01 %, 0/s | window path |
| graph-demo | scale | – → – | 0/0 → 0/0 | 66.35 → 58.03 | 8.30 %, 10/s → 7.14 %, 12/s | window path |
| kit-gallery | hover | 8.3/22.2/49.0 → 8.3/22.0/48.9 | 42/538 → 41/538 | 2.05 → 1.76 | 3.00 %, 470/s → 2.58 %, 460/s | window path |
| kit-gallery | press | 8.3/9.2/45.2 → 8.3/9.0/41.2 | 42/999 → 40/1004 | 1.38 → 1.18 | 6.02 %, 420/s → 5.20 %, 410/s | window path |
| kit-gallery | hover-nochange | – → – | 0/0 → 0/0 | – → – | 1.16 %, 335/s → 1.19 %, 333/s | window path |
| kit-gallery | idle | – → – | 0/0 → 0/0 | – → – | 0.00 %, 0/s → 0.01 %, 0/s | window path |
| kit-gallery | scale | 36.3/36.6/36.6 → 21.7/21.9/21.9 | 4/4 → 4/4 | 39.82 → 27.26 | 4.98 %, 21/s → 3.41 %, 22/s | window path |
| bar-with-panels | hover-bar | 48.5/48.7/48.7 → 48.5/48.7/48.7 | 4/6 → 4/6 | 3.58 → 3.85 | 0.85 %, 200/s → 0.91 %, 201/s | 0.00/0.23 → 0.00/0.18 |
| bar-with-panels | calendar-open | 0.2/8.7/8.7 → 0.2/8.7/8.7 | 0/20 → 0/18 | 0.88 → 0.87 | 0.54 %, 64/s → 0.51 %, 62/s | 0.00/0.22 → 0.00/0.18 |
| bar-with-panels | calendar-hover | 48.7/48.8/48.8 → 48.9/49.2/49.2 | 4/4 → 4/4 | 1.92 → 2.06 | 0.90 %, 207/s → 0.92 %, 207/s | 0.00/0.24 → 0.00/0.18 |
| bar-with-panels | calendar-close | 0.9/7.6/7.6 → 1.0/7.6/31.4 | 0/13 → 1/13 | 0.79 → 0.77 | 0.46 %, 68/s → 0.45 %, 68/s | 0.00/0.18 → 0.00/0.14 |
| bar-with-panels | volume-open | 6.7/8.7/8.8 → 6.7/8.7/8.7 | 0/12 → 0/12 | 1.49 → 1.37 | 0.70 %, 78/s → 0.64 %, 75/s | 0.00/0.37 → 0.00/0.25 |
| bar-with-panels | volume-hover | 40.4/40.8/40.8 → 40.4/41.0/41.0 | 8/8 → 8/8 | 2.08 → 2.01 | 0.88 %, 199/s → 0.85 %, 198/s | 0.00/0.27 → 0.00/0.20 |
| bar-with-panels | volume-close | 7.4/8.0/8.0 → 0.9/7.5/7.5 | 0/12 → 0/12 | 0.79 → 0.72 | 0.44 %, 51/s → 0.41 %, 50/s | 0.00/0.21 → 0.00/0.16 |
| bar-with-panels | status-open | 8.2/13.2/18.9 → 8.2/8.8/15.9 | 8/124 → 4/128 | 2.22 → 2.02 | 6.07 %, 112/s → 5.77 %, 113/s | 1.29/0.20 → 1.27/0.15 |
| bar-with-panels | status-hover | 16.2/40.6/40.8 → 15.9/40.5/40.9 | 8/12 → 8/12 | 1.99 → 2.02 | 0.84 %, 196/s → 0.85 %, 201/s | 0.00/0.26 → 0.00/0.20 |
| bar-with-panels | status-grow | 8.3/9.3/13.2 → 8.3/9.2/12.6 | 3/112 → 3/112 | 4.34 → 3.96 | 10.99 %, 179/s → 10.02 %, 184/s | 0.00/0.84 → 0.00/0.50 |
| bar-with-panels | status-shrink | 8.0/8.4/15.7 → 8.1/8.6/15.1 | 4/120 → 4/120 | 2.94 → 2.74 | 7.84 %, 190/s → 7.29 %, 190/s | 0.00/0.50 → 0.00/0.31 |
| bar-with-panels | status-close | 8.1/16.4/41.0 → 8.1/16.2/41.2 | 8/117 → 9/120 | 1.26 → 1.25 | 3.45 %, 112/s → 3.49 %, 112/s | 0.87/0.18 → 0.91/0.14 |
| bar-with-panels | side-right-open | 8.3/8.8/9.2 → 8.4/8.8/8.9 | 0/125 → 0/124 | 1.69 → 1.43 | 3.76 %, 110/s → 3.12 %, 107/s | 0.00/1.36 → 0.00/1.07 |
| bar-with-panels | side-right-hover | – → – | 0/0 → 0/0 | 33.74 → 37.08 | 0.69 %, 183/s → 0.76 %, 183/s | 0.00/1.19 → 0.00/0.61 |
| bar-with-panels | side-right-close | 8.2/8.6/9.1 → 8.2/8.6/9.1 | 0/101 → 0/102 | 1.44 → 1.13 | 4.02 %, 93/s → 3.19 %, 93/s | 0.00/1.25 → 0.00/0.92 |
| bar-with-panels | side-left-open | 8.1/10.0/14.1 → 8.2/9.7/14.4 | 4/134 → 3/133 | 1.51 → 1.43 | 3.60 %, 108/s → 3.38 %, 106/s | 0.40/0.43 → 0.44/0.33 |
| bar-with-panels | side-left-hover | – → – | 0/0 → 0/0 | – → – | 0.70 %, 188/s → 0.69 %, 188/s | –/– → –/– |
| bar-with-panels | side-left-close | 8.1/8.9/13.1 → 8.1/8.8/12.5 | 3/102 → 2/104 | 0.79 → 0.66 | 2.27 %, 94/s → 1.94 %, 100/s | 0.21/0.35 → 0.20/0.24 |
| bar-with-panels | hover-nochange | – → – | 0/0 → 0/0 | – → – | 0.92 %, 234/s → 0.87 %, 231/s | –/– → –/– |
| bar-with-panels | idle | – → – | 0/0 → 0/0 | – → – | 0.00 %, 0/s → 0.01 %, 0/s | –/– → –/– |
| bar-with-panels | scale | 0.7/1.0/2.1 → 0.5/1.2/1.3 | 0/12 → 0/12 | 1.19 → 1.01 | 0.39 %, 12/s → 0.33 %, 13/s | 0.00/0.69 → 0.00/0.48 |
| hello-status | hover | – → – | 0/0 → 0/0 | – → – | 0.89 %, 251/s → 0.96 %, 250/s | –/– → –/– |
| hello-status | press | 29.5/29.8/30.0 → 29.5/29.8/29.9 | 40/40 → 40/40 | 1.85 → 1.71 | 0.95 %, 119/s → 0.87 %, 119/s | 0.00/0.87 → 0.00/0.64 |
| hello-status | hover-nochange | – → – | 0/0 → 0/0 | – → – | 1.06 %, 316/s → 1.12 %, 316/s | –/– → –/– |
| hello-status | idle | – → – | 0/0 → 0/0 | – → 3.35 | 0.02 %, 1/s → 0.03 %, 1/s | –/– → 0.00/0.92 |
| hello-status | scale | 1.1/1.1/1.1 → 0.8/0.8/0.8 | 0/4 → 0/4 | 2.56 → 1.98 | 0.51 %, 10/s → 0.39 %, 9/s | 0.00/1.73 → 0.00/1.17 |
| tutorial-bar | hover | 48.3/48.6/48.6 → 48.1/48.5/48.5 | 2/2 → 2/2 | 6.15 → 6.22 | 0.85 %, 199/s → 0.74 %, 197/s | 0.00/0.36 → 0.00/0.33 |
| tutorial-bar | press | 29.8/48.8/48.8 → 30.0/48.7/49.0 | 26/26 → 26/26 | 2.75 → 2.58 | 0.79 %, 166/s → 0.76 %, 167/s | 0.00/0.42 → 0.00/0.30 |
| tutorial-bar | hover-nochange | – → – | 0/0 → 0/0 | – → – | 1.08 %, 264/s → 1.02 %, 267/s | –/– → –/– |
| tutorial-bar | idle | – → – | 0/0 → 0/0 | – → – | 0.01 %, 1/s → 0.02 %, 1/s | –/– → –/– |
| tutorial-bar | scale | 0.6/0.6/0.6 → 0.5/0.5/0.5 | 0/4 → 0/4 | 1.44 → 1.18 | 0.29 %, 10/s → 0.23 %, 10/s | 0.00/0.87 → 0.00/0.60 |
| hello-bar | hover | – → – | 0/0 → 0/0 | – → – | 0.68 %, 189/s → 0.72 %, 189/s | –/– → –/– |
| hello-bar | press | 29.9/30.0/30.0 → 29.9/30.0/30.1 | 16/16 → 16/16 | 2.13 → 2.14 | 0.81 %, 159/s → 0.82 %, 160/s | 0.00/0.42 → 0.00/0.31 |
| hello-bar | hover-nochange | – → – | 0/0 → 0/0 | – → – | 1.20 %, 320/s → 1.20 %, 320/s | –/– → –/– |
| hello-bar | idle | – → – | 0/0 → 0/0 | – → – | 0.00 %, 0/s → 0.00 %, 0/s | –/– → –/– |
| hello-bar | scale | 0.5/0.5/0.5 → 0.4/0.5/0.5 | 0/4 → 0/4 | 1.30 → 1.08 | 0.26 %, 9/s → 0.22 %, 9/s | 0.00/0.80 → 0.00/0.56 |
| hello-window | hover | – → – | 0/0 → 0/0 | – → – | 0.95 %, 328/s → 1.05 %, 327/s | window path |
| hello-window | press | – → – | 0/0 → 0/0 | 2.41 → 2.29 | 0.48 %, 50/s → 0.45 %, 49/s | window path |
| hello-window | type | – → – | 0/0 → 0/0 | 0.58 → 0.57 | 0.34 %, 50/s → 0.34 %, 50/s | window path |
| hello-window | hover-nochange | – → – | 0/0 → 0/0 | – → – | 1.04 %, 330/s → 1.07 %, 327/s | window path |
| hello-window | idle | – → – | 0/0 → 0/0 | – → – | 0.00 %, 0/s → 0.00 %, 0/s | window path |
| hello-window | scale | 25.1/25.3/25.3 → 14.9/15.8/15.8 | 4/4 → 4/4 | 24.91 → 15.77 | 3.12 %, 8/s → 1.97 %, 8/s | window path |
| minimal-shell | hover | – → – | 0/0 → 0/0 | – → – | 0.98 %, 328/s → 1.05 %, 327/s | window path |
| minimal-shell | press | – → – | 0/0 → 0/0 | 2.36 → 2.33 | 0.47 %, 49/s → 0.46 %, 48/s | window path |
| minimal-shell | type | – → – | 0/0 → 0/0 | 0.80 → 0.77 | 0.47 %, 50/s → 0.46 %, 50/s | window path |
| minimal-shell | hover-nochange | – → – | 0/0 → 0/0 | – → – | 0.96 %, 331/s → 1.09 %, 326/s | window path |
| minimal-shell | idle | – → – | 0/0 → 0/0 | – → – | 0.00 %, 0/s → 0.00 %, 0/s | window path |
| minimal-shell | scale | 24.8/25.1/25.1 → 14.5/14.6/14.6 | 4/4 → 4/4 | 24.77 → 15.79 | 3.10 %, 9/s → 1.97 %, 8/s | window path |

### Timing headlines

1. **A full repaint at a new scale got much cheaper.** In the scale control, CPU per frame falls 37 % in hello-window (24.9 → 15.8 ms) and 36 % in minimal-shell. It falls 32 % in kit-gallery (39.8 → 27.3), 13 % in graph-demo (66.4 → 58.0) and 15-23 % on the bars. The window frames there come faster to match: hello-window gap p50 25.1 → 14.9 ms, kit-gallery 36.3 → 21.7.
2. **Bar and panel paint per frame falls 21-40 %.** hello-status press 0.87 → 0.64 ms, tutorial-bar 0.42 → 0.30, hello-bar 0.42 → 0.31. In bar-with-panels: status grow 0.84 → 0.50 and shrink 0.50 → 0.31, side-right open 1.36 → 1.07 and close 1.25 → 0.92, side-left close 0.35 → 0.24. Prepare does not move (status open 1.29 → 1.27, status close 0.87 → 0.91). Process CPU per frame falls less, because the worker's share stays: side-right close -22 %, open -15 %, status grow -9 %, hello-status press -8 %, tutorial-bar -6 %, hello-bar 0.
3. **kit-gallery uses 14 % less CPU per frame.** Hover 2.05 → 1.76 ms and press 1.38 → 1.18; its CPU share falls from 3.0 to 2.6 % and from 6.0 to 5.2 %. The small windows move 1-5 % (hello-window press 2.41 → 2.29), so their 25-30 % allocation cut barely shows in CPU at this frame cost.
4. **Frame pacing is unchanged.** Burst gaps and >12 ms counts match within a few frames everywhere except graph-demo hover, whose counts follow its frame count (item 6). Slides run at p95 8.4-10.0 ms in both builds (one 120 Hz frame is 8.3 ms). Status open got smoother (p95 13.2 → 8.8 ms, >12 ms 8 → 4 of about 125). One 31 ms gap appears in an AFTER calendar close.
5. **Idle is unchanged and quiet.** Idle runs at 0.00-0.03 % CPU and at most 1 wakeup/s, with no frames, in both builds (one AFTER hello-status run caught the clock's minute tick: 2 frames). A no-change hover costs 0.9-1.2 % CPU and 230-330 wakeups/s in both, about 2-2.7 per 125 Hz pointer event. Hover phases that draw few or no frames move by ±0.1 points of CPU, mostly up in AFTER (hello-window 0.95 → 1.05 %, tutorial-bar 0.85 → 0.74 % the other way). That fits count headline 6: one more allocation per pointer event under `BEAD_FRAME_TRACE`, which every run sets.
6. **graph-demo: CPU per frame changes by 3 % or less, and hover draws fewer frames (not settled).**
   - CPU per frame: hover 32.8 → 31.7 ms, select 39.5 → 38.7, zoom 70.8 → 71.6, pan 37.1 → 37.5. The 84-98 % cut in KiB per frame barely shows, because the frame cost is raster.
   - Hover draws fewer frames: BEFORE 93-99 per run, AFTER 77-92. AFTER's frames are 4 % faster (wall 31.9 → 30.7 ms) and its in-burst gaps shorter (p50 34.5 → 32.8). The missing frames show up as pauses of 50 ms or more, 26-28 → 30-33 per run, spread across the whole sweep. Hover CPU therefore falls from 44.5 to 38.1 %.
   - The two superseded AFTER runs of 01:29 had as many short gaps as BEFORE (67 per run). At the count size `90e86fb2` drew 94 → 92 frames.
   - It is not settled whether AFTER skips redundant redraws or delivers hover later. A `90e86fb2` base pair at this size would tell; that build is ready.

### Guard summary

Before each run, the guard reset swap when 64 MiB or more was in use (only with MemAvailable above swap used plus 8 GiB) and checked that nothing else ran. After each run it checked again for overlap. There were 51 attempts:

- **36 used.**
- **13 superseded** (the first driver, above).
- **2 discarded for overlap.** Each was rerun once and the rerun was clean:
  - graph-demo-after-r2 at 02:09:42. Rerun: the lead's container overlapped. A 2 s container started at 02:09:51 and fell between the guard's snapshots.
  - bar-with-panels-after-r1 at 01:59:53. A sub-second container ran at 02:00:18. It was found by checking every run window against the container daemon's start and die events.

That check found nothing in any other window. No start guard refused and no end guard reported OVERLAP. No run is missing.

| example | runs used | first-last start | 1-min load at start | swap reset before the run (swap before) |
|---|---|---|---|---|
| graph-demo | 8 | 02:08-02:45 | 0.23-3.51 | 1 (1073 MiB), else 0 MiB |
| kit-gallery | 4 | 02:37-02:40 | 0.18-2.73 | 1 (924 MiB), else 0 MiB |
| bar-with-panels | 4 | 01:58-02:41 | 0.00-0.20 | 0 |
| hello-window | 4 | 01:46-02:22 | 0.00-1.34 | 0 |
| minimal-shell | 4 | 01:48-01:50 | 0.03-0.12 | 0 |
| hello-status | 4 | 01:51-01:53 | 0.02-0.16 | 0 |
| tutorial-bar | 4 | 01:54-01:55 | 0.08-0.38 | 0 |
| hello-bar | 4 | 01:56-01:58 | 0.02-0.11 | 0 |

A 1-min load above 1 appears only in the first run after another heavy job: the average lags, and no other container ran. Swap was 0 MiB at every start once reset. The end-of-run load was 0.00-1.89.

### Timing caveats

- Headless sway answers frame callbacks at once, so burst gaps measure Bead's own pacing behind a software compositor at 120 Hz, not a display.
- CPU per frame is the whole process (worker, render loop and pointer handling) over the phase's frames. Phases with few frames and many pointer events, such as bar hovers (4-6 frames), mostly measure the pointer path; that is why their per-frame CPU moves ±8 %.
- **Closing a layer panel with Escape can kill the session.** The count half's "Escape does not reach a layer panel" came from the rig: its discovery ran before the long-lived keyboard existed. With that keyboard, Escape closes the calendar or volume panel (`PANEL_SURFACE_UNMAPPED`), and the close itself then failed with `zwlr_layer_surface_v1: wrong configure serial` and a fatal Wayland error, within 0.3 ms of the close and before any reopen, in all 3 probes: BEFORE and AFTER at scale 1.5 on the first Escape (calendar), BEFORE at scale 1 on the second (volume). Closing with the panel's own button never failed. The scripts close panels that way, so no timed run is affected.
