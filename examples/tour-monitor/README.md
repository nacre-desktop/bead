# Tour: system monitor

![A graphite system monitor with monospace figures, a CPU area chart, per-core bars, a memory ring, network sparklines, disk meters and a process list, over a moonlit sea.](../../docs/images/tour/monitor.webp)

A system monitor in a graphite instrument style: an area chart, per-core bars, a memory ring, network sparklines, disk meters and a process list, with hairline rules and monospace figures.

```sh
bead check examples/tour-monitor
bead run examples/tour-monitor
```

- Charts are `ui.Polyline`s (the area is a closed, filled one), the ring is two `ui.Arc`s and the meters are `kit.LevelMeter`. Click a process to select it.
- Every reading is **demo data** from fixed curves. A real widget would feed them from declared commands ([manifest](../../docs/reference/manifest.md)).
- Style: graphite with mint, blue and amber data colours from `palette.json`; figures in JetBrains Mono, labels in Inter (both OFL).
- Art: the photo is "Celestial Jellyfish - photomotage" by W.carter, [CC0 on Wikimedia Commons](https://commons.wikimedia.org/wiki/File:Celestial_Jellyfish_-_photomotage.jpg). How the picture was taken: [`tools/tour`](../../tools/tour/README.md).
