# Tour captures

[`capture.sh`](capture.sh) takes the pictures of the README tour and its hero: each `examples/tour-*` app runs with `bead run` in its own private headless sway session (pixman renderer, one 2560x1440 output at scale 2) over a wallpaper, a private virtual pointer opens its panel or hovers a tile, and `grim` takes one frame. The hero runs five tour apps at once, each a copy with [`hero-palette.json`](hero-palette.json) in place of its own palette. Pillow crops the frames and writes the WebP files that go to `docs/images/tour/`.

```sh
cargo build --release --locked -p bead-cli
cargo build --release --locked -p bead-wayland --example private-pointer
tools/tour/capture.sh /tmp/tour   # writes /tmp/tour/<name>.png and <name>.webp
```

Run it in a throwaway container or VM, never inside your desktop session. It needs sway, swaybg, grim, dbus-run-session, curl, and python3 with Pillow (WebP) and fontTools. `SWAY` can name another sway binary, for example a copy without file capabilities where the container cannot grant them.

## Fonts

The examples name their faces and fall back to the system font without them. The captures install, under `$XDG_DATA_HOME/fonts`, the files listed with their hashes in [`fonts.txt`](fonts.txt), from [google/fonts](https://github.com/google/fonts) at a fixed revision, all under the SIL Open Font License: Inter, JetBrains Mono, Space Grotesk, Fraunces, Orbitron and Nunito, plus Noto Sans for text that names no face (the kit's own labels), which Bead's font fallback picks first. Icons come from the kit's icon family (`kit.tokens.fonts.icon`, `icons` by default): the capture installs a copy of the Material Symbols Rounded subset in `crates/bead-test/fonts/FixtureSymbols.ttf` (Apache-2.0) renamed to `icons`; the repository file is unchanged.

## Art

No image comes from anywhere but this list.

- Procedural, from [`art.py`](art.py) with fixed seeds: `topo.jpg` (terminal bar), `bauhaus.png` (launcher), `synthwave.jpg` (now playing), `pastel.jpg` (control centre), and the album art in `examples/tour-now-playing/view/art.jpg`.
- Photos from Wikimedia Commons, all CC0 (public domain dedication), cropped to 16:9 and resized to 2560x1440:
  - [`wallpapers/jellyfish.jpg`](wallpapers/jellyfish.jpg) (hero, system monitor): ["Celestial Jellyfish - photomotage"](https://commons.wikimedia.org/wiki/File:Celestial_Jellyfish_-_photomotage.jpg) by W.carter.
  - [`wallpapers/coast.jpg`](wallpapers/coast.jpg) (dock): ["Still and clear sea"](https://commons.wikimedia.org/wiki/File:Still_and_clear_sea.jpg) by Jdszekeres.
  - [`wallpapers/canyon.jpg`](wallpapers/canyon.jpg) (notification centre): ["Grand Canyon South Rim at Sunset"](https://commons.wikimedia.org/wiki/File:Grand_Canyon_South_Rim_at_Sunset.jpg) by Mgimelfarb.
  - `examples/tour-lock/view/aurora.jpg` (the lock screen's own background): ["Aurora in Fairbanks"](https://commons.wikimedia.org/wiki/File:Aurora_in_Fairbanks.jpg) by Karthik Sridharan.

Names, messages, tracks and readings in every tour app are made up.
