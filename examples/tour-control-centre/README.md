# Tour: control centre

![A soft pastel control centre: rounded lavender, mint and pink toggles, brightness and volume sliders, a mini player and a power-mode segment, under a bar of floating pills.](../../docs/images/tour/control-centre.webp)

A control centre in soft pastels under a bar of three floating pills. The status pill opens a panel with big rounded toggles, brightness and volume sliders, a mini player and a power-mode switch.

```sh
bead check examples/tour-control-centre
bead run examples/tour-control-centre
```

- Toggles take a pastel container colour when on; the sliders are `kit.SliderTile` and the mode switch is `kit.Segment`. The focused workspace dot widens with `ui.animated`.
- The clock comes from the `clock` desktop service. Every toggle, level and track is **demo data**; a real centre would bind the `network_devices`, `bluetooth_devices`, `audio` and `power` services ([services](../../docs/reference/services.md)).
- Style: lavender, mint and rose on near-white from `palette.json`; the face is Nunito (OFL).
- Art: the wallpaper in the picture is Pastel Bloom Tree by [防人](https://www.pixiv.net/artworks/97312103). It belongs to its artist and is not part of Bead. How the picture was taken: [`tools/tour`](../../tools/tour/README.md).
