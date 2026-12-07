# Tour: terminal bar

![A thin near-black bar with green monospace workspaces, a shell prompt, readings and a bracketed clock, and its cal dropdown, over green contour lines.](../../docs/images/tour/bar.webp)

A minimal top bar in a terminal style: one monospace face, the focused workspace as an inverse block, a prompt with a blinking cursor, readings with a sparkline, and a clock that opens `cal`.

```sh
bead check examples/tour-bar
bead run examples/tour-bar
```

- Click a workspace to focus it; click the clock for the month. The cursor blinks on and off once a second: a `computed` value follows the clock service's seconds and `ui.pick` swaps the cursor's fill, so the view does not rerun and nothing is drawn between ticks.
- The clock and the month come from the `clock` desktop service. Workspaces, the prompt and the readings are **demo data**.
- Style: phosphor green on near-black from `palette.json` roles; the face is JetBrains Mono (OFL), and Bead falls back to the system font without it.
- Art: the wallpaper in the picture is `topo.jpg` from [`tools/tour/art.py`](../../tools/tour/art.py) (procedural, fixed seed). How the picture was taken: [`tools/tour`](../../tools/tour/README.md).
