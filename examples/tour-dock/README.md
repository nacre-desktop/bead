# Tour: floating dock

![A translucent glass dock with colourful app tiles and a name tag over the hovered tile, floating over a teal and yellow rooftop.](../../docs/images/tour/dock.webp)

A floating glass dock: a translucent shelf with a light border, a soft shadow and a radial sheen, app tiles that press in, running dots, and a name tag that fades in over the tile under the pointer.

```sh
bead check examples/tour-dock
bead run examples/tour-dock
```

- The layer reserves no space (`exclusive = false`) and only the shelf takes pointer input (`input = "children"`), so clicks around it reach the windows below.
- Name tags use `visible_on_hover`, which fades in the paint stage with no Luau run. Tile colours are palette roles: another `palette.json` re-themes the dock.
- The apps and running dots are **demo data**; a click only records the app's name.
- There is no background blur: the glass is translucency, a border and a sheen. Blur behind a surface is the compositor's job.
- Style: light glass from `palette.json`; labels in Inter (OFL), icons from the icon font (`kit.tokens.fonts.icon`).
- Art: the wallpaper in the picture is Fisheye Rooftop by [Tanaka Hirotaka](https://x.com/tanakahirotaka). It belongs to its artist and is not part of Bead. How the picture was taken: [`tools/tour`](../../tools/tour/README.md).
