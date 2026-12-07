# Tour: launcher

![A flat, bold launcher with ink borders and hard shadows: a search field, category chips, yellow, blue, red and black app tiles and a result list, over a Bauhaus pattern.](../../docs/images/tour/launcher.webp)

A flat and bold launcher: a search button in a transparent strip opens a panel with a search field, category chips, pinned apps as big tiles and a result list that filters as you type.

```sh
bead check examples/tour-launcher
bead run examples/tour-launcher
```

- The field starts with the demo text `te`; type to filter, the chips narrow the results; Enter or a click "opens" the first item. The filter is a `computed` list in `view/behavior.luau`, drawn with `ui.Repeat`, and rows slide to their new places (`reflow`).
- The hard print shadows are plain boxes: `view/style.luau` puts an `outline` box five pixels behind each face, shared by the strip and the panel through `require("style")`.
- Every app, file and command is **demo data**.
- Style: cream, ink and three loud roles (`primary`, `secondary`, `tertiary`) from `palette.json`; the face is Space Grotesk (OFL).
- Art: the wallpaper in the picture is `bauhaus.png` from [`tools/tour/art.py`](../../tools/tour/art.py) (procedural, fixed seed). How the picture was taken: [`tools/tour`](../../tools/tour/README.md).
