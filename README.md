<p align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/images/bead-dark.svg"><img src="docs/images/bead-light.svg" width="180" alt="Bead icon"></picture></p>

<h1 align="center">Bead</h1>

<h3 align="center">Build your own Wayland shell.</h3>

<p align="center">Bars, docks, launchers, notification centres, lock screens: in Bead each one is a folder with a <code>bead.toml</code> and a few Luau files.<br>
Bead draws it, animates it and reloads it live while you edit. Written in Rust, no Rust needed to use it.</p>

<p align="center"><a href="#tour">Tour</a> · <a href="#quick-start">Quick start</a> · <a href="#features">Features</a> · <a href="#performance">Performance</a> · <a href="#documentation">Documentation</a> · <a href="LICENSE">MIT licence</a></p>

![A desktop at output scale 2: a terminal-style top bar, a system monitor with graphs on the left, a notification and a now-playing card on the right and a glass dock at the bottom, all in one amber and navy palette, over a night photo of a lake with a glowing jellyfish in the sky.](docs/images/tour/hero.webp)
<sub>Five of the tour apps below running together, re-themed by one shared palette ([`tools/tour/hero-palette.json`](tools/tour/hero-palette.json)) in place of their own. Headless sway at output scale 2; everything but the clock is demo data. Photo: "Celestial Jellyfish - photomotage" by W.carter, [CC0](https://commons.wikimedia.org/wiki/File:Celestial_Jellyfish_-_photomotage.jpg).</sub>

## Tour

Eight small apps, one folder each, each in its own style. Every picture is a real `bead run` in a private headless Wayland session at output scale 2, with made-up data and generated or CC0 art ([how they were made](tools/tour/README.md)). Click one for its code.

<table>
<tr>
<td width="50%"><a href="examples/tour-bar/"><img src="docs/images/tour/bar.webp" width="400" alt="A terminal-style bar and its cal dropdown over green contour lines."></a><br><b><a href="examples/tour-bar/">Terminal bar</a></b>: one monospace face, an inverse-block workspace and a <code>cal</code> dropdown.</td>
<td width="50%"><a href="examples/tour-dock/"><img src="docs/images/tour/dock.webp" width="400" alt="A translucent glass dock over a clear sea."></a><br><b><a href="examples/tour-dock/">Floating dock</a></b>: a glass shelf, app tiles that press in and name tags on hover.</td>
</tr>
<tr>
<td><a href="examples/tour-launcher/"><img src="docs/images/tour/launcher.webp" width="400" alt="A flat, bold launcher with ink borders and hard shadows over a Bauhaus pattern."></a><br><b><a href="examples/tour-launcher/">Launcher</a></b>: flat and bold, with results that filter as you type.</td>
<td><a href="examples/tour-notifications/"><img src="docs/images/tour/notifications.webp" width="400" alt="An editorial notification centre in espresso and terracotta over a canyon at sunset."></a><br><b><a href="examples/tour-notifications/">Notification centre</a></b>: warm editorial, from one toast to a page grouped by app.</td>
</tr>
<tr>
<td><a href="examples/tour-now-playing/"><img src="docs/images/tour/now-playing.webp" width="400" alt="A neon media card over a synthwave sunset."></a><br><b><a href="examples/tour-now-playing/">Now playing</a></b>: dark neon, blurred album art and a pulsing equalizer.</td>
<td><a href="examples/tour-monitor/"><img src="docs/images/tour/monitor.webp" width="400" alt="A graphite system monitor with charts over a night lake."></a><br><b><a href="examples/tour-monitor/">System monitor</a></b>: an instrument panel of charts, rings, meters and processes.</td>
</tr>
<tr>
<td><a href="examples/tour-lock/"><img src="docs/images/tour/lock.webp" width="400" alt="A lock screen with a large clock over the northern lights."></a><br><b><a href="examples/tour-lock/">Lock screen</a></b>: smoked glass, an oversized clock and a masked password field.</td>
<td><a href="examples/tour-control-centre/"><img src="docs/images/tour/control-centre.webp" width="400" alt="A pastel control centre with rounded toggles and sliders."></a><br><b><a href="examples/tour-control-centre/">Control centre</a></b>: soft pastels, big toggles, sliders and a mini player.</td>
</tr>
</table>

## Quick start

Build the `bead` CLI from this checkout and run any example in your Wayland session. The build needs the Rust toolchain from [`rust-toolchain.toml`](rust-toolchain.toml) and the system packages in the first step of [CI](.github/workflows/ci.yml).

```sh
cargo build --release --locked -p bead-cli
target/release/bead run examples/tour-dock
```

Your own bar is four small files. `my-bar/bead.toml`:

```toml
id = "org.example.MyBar"
title = "My bar"

[layer]
edge = "top"
size = 32

[services]
desktop = ["clock"]
```

`my-bar/palette.json`:

```json
{ "formatVersion": 1, "colours": { "surface": "16161e", "onSurface": "e4e4ef", "primary": "8ab4ff" } }
```

`my-bar/view/behavior.luau` holds the app's state and actions; this bar has none:

```luau
return { stores = {}, actions = {}, computed = {} }
```

`my-bar/view/main.luau`:

```luau
local ui = require("bead.ui")
return ui.Row { id = "bar", width = "fill", height = "fill", align = "center", padding_left = 14, padding_right = 14,
    fill = "surface",
    ui.Text { id = "hello", text = "hello, bead", width = 0, grow = 1, height = 20, color = "primary" },
    ui.Text { id = "clock", text = ui.bind("desktop.clock"), width = "content", height = 20, color = "onSurface" },
}
```

Check it without a compositor, then run it and edit `main.luau` while it runs:

```sh
target/release/bead check my-bar
target/release/bead run my-bar
```

A valid save swaps the new view in. A broken one keeps the last working UI on screen and names the file and line, for example `UI_ERROR view/main.luau:3:1: syntax error`. Next: the [bar tutorial](docs/tutorial/bar.md) (about 15 minutes), then a [widget](docs/tutorial/widget.md) and a [popup](docs/tutorial/popup.md).

## Features

- **Folder apps.** A manifest and Luau views; Rust only if you want your own host. See the [manifest](docs/reference/manifest.md) and [Luau UI](docs/reference/luau-ui.md) references.
- **Validated live reload.** Bead builds the complete new view before it swaps it in, so a broken edit never blanks the screen.
- **Bars, floating layers, popup panels and edge lips** on any screen edge, with keyboard focus, Escape and click-outside handled ([manifest](docs/reference/manifest.md)).
- **Motion that runs no Luau per frame.** `ui.animated`, `ui.pulse` and tracks are sampled by the paint stage; panels reveal and slide with one motion profile ([motion](docs/reference/luau-ui.md#motion)).
- **Kit components.** Tiles, sliders, chips, segments, notification rows, a password field, a graph canvas and more ([kit](docs/reference/kit.md)).
- **Palette roles and tokens.** Views paint with roles such as `surface` and `primary`, so a new `palette.json` re-themes an app ([components](docs/COMPONENTS.md)).
- **Desktop services as stores.** Clock, audio, battery, network, Bluetooth, media players, power profiles, workspaces and the tray, opt-in per app ([services](docs/reference/services.md)).
- **Checks without a compositor.** `bead check` validates and renders every view on the CPU, so CI can run it.
- **Embeddable.** A Rust host can mount the same views ([Rust hosts](docs/reference/rust-hosts.md), [`examples/minimal-shell`](examples/minimal-shell/README.md)).

## Performance

Bead alone, running [`examples/tour-bar`](examples/tour-bar/). Memory and CPU count the `bead` process only.

| Measure | Result |
| --- | --- |
| Memory (PSS), 10 min idle after 60 s | 18.3 MiB median (18.1 to 18.4, n = 61 samples every 10 s) |
| Idle CPU, same 10 min | 0.18% of one core (0.1 to 0.3% per 10 s, n = 60), with the cursor blinking once a second |
| Start-up to first frame | 41.4 ms median (41.0 to 42.1 ms, n = 5), after one first start following the build (43.1 ms) |
| Validated reload, save to swapped frame | 57.7 ms median (55.7 to 61.2 ms, n = 4); rebuilding and validating the new view took 3.7 ms (3.6 to 3.9 ms, n = 5). A broken save was rejected and the last good bar kept |
| `cal` panel slide, 5 opens and 5 closes | open: 30 to 32 frames in 203 to 205 ms; close: 25 frames in 181 to 185 ms; longest gap between frames 8.7 ms (one frame is 8.3 ms) |

Measured on 7 Dec 2026 in two sessions on one machine, with the framework at `66ee7bcf` and the tour apps as committed here (the reload and slide rows were measured before the tour bar's cursor changed from a per-frame pulse to a once-a-second blink): release build (rustc 1.100.0), AMD Ryzen 5 7600, Linux 7.3.6, a private headless sway 1.12 rendering with GLES2 on the Radeon 610M (radeonsi, Mesa 26.3.1), one 2560x1440 output at scale 2 and 120 Hz; Bead drew with its CPU renderer.

## Documentation

- [Documentation index](docs/README.md): tutorials, references, decisions and specifications.
- [Example gallery](examples/README.md): the tour, the tutorial bars, a graph canvas, the kit gallery and a standalone Rust host.
- [Framework crates](crates/README.md).

**Status:** actively developed. The crates are not published to crates.io; applications pin a reviewed Git revision, and APIs may change between revisions.

## The family

<table>
<tr>
<td align="center" width="20%"><a href="https://github.com/nacre-desktop/nacre"><picture><source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/nacre-desktop/nacre/main/assets/branding/nacre-dark.svg"><img src="https://raw.githubusercontent.com/nacre-desktop/nacre/main/assets/branding/nacre-light.svg" width="56" alt="Nacre icon"></picture><br><b>Nacre</b></a><br><sub>the desktop: bar, launcher, panels, settings</sub></td>
<td align="center" width="20%"><a href="https://github.com/nacre-desktop/lamella"><picture><source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/nacre-desktop/nacre/main/assets/branding/lamella-dark.svg"><img src="https://raw.githubusercontent.com/nacre-desktop/nacre/main/assets/branding/lamella-light.svg" width="56" alt="Lamella icon"></picture><br><b>Lamella</b></a><br><sub>the compositor: windows, workspaces, stacks</sub></td>
<td align="center" width="20%"><picture><source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/nacre-desktop/nacre/main/assets/branding/bead-dark.svg"><img src="https://raw.githubusercontent.com/nacre-desktop/nacre/main/assets/branding/bead-light.svg" width="56" alt="Bead icon"></picture><br><b>Bead</b><br><sub>the framework its interface is built with</sub></td>
<td align="center" width="20%"><a href="https://github.com/nacre-desktop/orient"><picture><source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/nacre-desktop/nacre/main/assets/branding/orient-dark.svg"><img src="https://raw.githubusercontent.com/nacre-desktop/nacre/main/assets/branding/orient-light.svg" width="56" alt="Orient icon"></picture><br><b>Orient</b></a><br><sub>the engine that turns a wallpaper into a palette</sub></td>
<td align="center" width="20%"><a href="https://github.com/nacre-desktop/clasp"><picture><source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/nacre-desktop/nacre/main/assets/branding/clasp-dark.svg"><img src="https://raw.githubusercontent.com/nacre-desktop/nacre/main/assets/branding/clasp-light.svg" width="56" alt="Clasp icon"></picture><br><b>Clasp</b></a><br><sub>the lock and login screen</sub></td>
</tr>
</table>

## Contributing and licence

See [CONTRIBUTING.md](CONTRIBUTING.md) and the [security policy](SECURITY.md). Bead is MIT licensed ([`LICENSE`](LICENSE)); third-party components keep their own notices under `vendor/` and `crates/bead-test/fonts/`, and the tour's photos are CC0, credited in [`tools/tour`](tools/tour/README.md).

[Nacre](https://github.com/nacre-desktop/nacre), a desktop built on Bead.
