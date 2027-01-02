# Tour: system monitor

![A graphite system monitor with monospace figures, a CPU area chart, per-core bars, a memory ring, network sparklines, disk meters and a process list, beside an illustration in blue.](../../docs/images/tour/monitor.webp)

A system monitor in a graphite instrument style: an area chart, per-core bars, a memory ring, network sparklines, disk meters and a process list, with hairline rules and monospace figures.

```sh
bead check examples/tour-monitor
bead run examples/tour-monitor
```

- Charts are `ui.Polyline`s (the area is a closed, filled one), the ring is two `ui.Arc`s and the meters are `kit.LevelMeter`. Click a process to select it.
- Every reading is **demo data** from fixed curves. A real widget would feed them from declared commands ([manifest](../../docs/reference/manifest.md)).
- Style: graphite with mint, blue and amber data colours from `palette.json`; figures in JetBrains Mono, labels in Inter (both OFL).
- Art: the wallpaper in the picture is Kronii, Lock and Load by [Yog](https://www.pixiv.net/en/artworks/135508854). It belongs to its artist and is not part of Bead. How the picture was taken: [`tools/tour`](../../tools/tour/README.md).
