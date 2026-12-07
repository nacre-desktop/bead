# Tour: now playing

![A dark neon media card with glowing magenta edges, blurred album art behind smoked glass, a neon title, an equalizer and playback controls, over a synthwave sunset.](../../docs/images/tour/now-playing.webp)

A now-playing card in dark neon: the album art blurred behind a smoked-glass face, a magenta glow, a title with a neon text shadow, a pulsing equalizer, a two-colour progress bar and controls.

```sh
bead check examples/tour-now-playing
bead run examples/tour-now-playing
```

- Play, skip, like, shuffle and repeat work on local state. The equalizer bars pulse with `ui.pulse` while playing; the glow is a `radial` gradient and the blur is the image's own `blur`.
- Tracks and artist are **demo data**. A real card would bind the `media` desktop service ([services](../../docs/reference/services.md)).
- Style: violet, magenta and cyan from `palette.json`; the title face is Orbitron and the text Inter (both OFL).
- Art: `view/art.jpg` and the wallpaper in the picture (`synthwave.jpg`) come from [`tools/tour/art.py`](../../tools/tour/art.py) (procedural, fixed seeds). How the picture was taken: [`tools/tour`](../../tools/tour/README.md).
