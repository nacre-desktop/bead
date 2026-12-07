# Example gallery

Build the `bead` CLI first (see [Quick start](../README.md#quick-start)), then run commands from the repository root. Folder apps can be checked without a compositor; running them needs a Wayland session.

## Tour

Eight small apps, each in its own style, shown in the [README](../README.md#tour). Each has its own README with a picture; run any of them with `bead run examples/<name>` and check it with `bead check examples/<name>`.

| Example | Style | Shows |
|---|---|---|
| [tour-bar](tour-bar/) | Terminal: monospace, phosphor green | A minimal top bar: workspaces, a prompt with a blinking cursor, readings and a `cal` dropdown from the clock. |
| [tour-dock](tour-dock/) | Translucent glass | A floating dock that reserves no space: app tiles, running dots and name tags on hover. |
| [tour-launcher](tour-launcher/) | Flat and bold | A search button that opens a launcher: category chips, pinned tiles and results that filter as you type. |
| [tour-notifications](tour-notifications/) | Warm editorial | A notification centre on the right edge: one toast, or a page grouped by app with Quiet and Clear all. |
| [tour-now-playing](tour-now-playing/) | Dark neon | A media card: blurred album art, a neon title, a pulsing equalizer, progress and controls. |
| [tour-monitor](tour-monitor/) | Graphite instrument | A system monitor: area chart, per-core bars, memory ring, network sparklines, disks and processes. |
| [tour-lock](tour-lock/) | Smoked glass over a photo | A lock screen look (it locks nothing): a large clock, an avatar and a masked password field. |
| [tour-control-centre](tour-control-centre/) | Soft pastel | A bar of floating pills whose status pill opens a control centre: toggles, sliders, a player and a power mode. |

All tour data is made up except the clock; the art is generated or CC0 ([credits](../tools/tour/README.md)).

## More examples

| Example | Shows | Check and run |
|---|---|---|
| [hello-window](hello-window/) | Basic window, text input, behavior action, computed counter. | `bead check examples/hello-window`; `bead run examples/hello-window` |
| [hello-bar](hello-bar/) | Minimal layer-shell bar with a title and fixed-width clock label. | `bead check examples/hello-bar`; `bead run examples/hello-bar` |
| [hello-status](hello-status/) | Workspace buttons and focused window title, desktop clock, battery, audio, media and power status, and a declared `uname` command. | `bead check examples/hello-status`; `bead run examples/hello-status` |
| [tutorial-bar](tutorial-bar/) | The [bar tutorial](../docs/tutorial/bar.md)'s bar: centered clock, battery, volume and mute action. | `bead check examples/tutorial-bar`; `bead run examples/tutorial-bar` |
| [bar-with-panels](bar-with-panels/) | Bar whose clock, volume and Status buttons open Luau popup panels declared in `[panels]`; Status is a peek that grows into a larger panel. | `bead check examples/bar-with-panels`; `bead run examples/bar-with-panels` |
| [graph-demo](graph-demo/) | `kit.GraphCanvas` with a seeded 2k/10k graph: worker layout, hover, select, pan and zoom. | `bead check examples/graph-demo`; `bead run examples/graph-demo` |
| [kit-gallery](kit-gallery/) | One of each review component from specs 0274, 0276 and 0280: `Segment`, `Chip`, `Tag`, `LinkRow`, `SliderTile` end slot, `ToggleTile`, `EmptyState`, `NoticeRow`, a rounded `Image`, a shadowed `Card`, hover-only dismiss buttons, press scale and a reflowing toast stack. | `bead check examples/kit-gallery`; `bead run examples/kit-gallery` |
| [showcase](showcase/) | Translucent top bar and a dashboard panel (calendar, weather, gauges, media card, toggles, sliders) built only from kit widgets and tokens, palette picked from a generated wallpaper. Demo data. | `bead check examples/showcase`; `bead run examples/showcase` |
| [minimal-shell](minimal-shell/) | Standalone Rust host, stateful Luau window, bundled plugin, reload and CPU check. | `cargo run -p bead-minimal-shell --locked -- --check`; `cargo run -p bead-minimal-shell --locked` |
| [plugins](plugins/) | A third-party widget plugin with settings, in a richer package shape for hosts that define one. | Mounted by a host, not run alone; the [widget tutorial](../docs/tutorial/widget.md) shows the minimal plugin shape. |

## Screenshots

Captured with `bead run` in a headless sway session. Services the capture host did not have show as unavailable.

**hello-window**

![hello-window: title, subtitle, name field and counter button](../docs/images/hello-window.png)

**hello-bar**

![hello-bar: title on the left, clock label on the right](../docs/images/hello-bar.png)

**hello-status**

![hello-status: clock, battery, volume, mute and volume buttons, kernel release, media and power profile](../docs/images/hello-status.png)

**tutorial-bar**

![tutorial-bar: title, centered clock, battery, mute button and volume](../docs/images/tutorial-bar.png)
