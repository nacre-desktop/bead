-- SPDX-License-Identifier: MIT
-- A system monitor in a graphite instrument style: monospace figures, hairline rules, an area chart
-- (two `ui.Polyline`s, one closed and filled), per-core bars, a memory ring (`ui.Arc`), network
-- sparklines, disk meters (kit.LevelMeter) and a process list. Every reading is demo data drawn from
-- fixed curves, so the picture is the same on every run.
local ui = require("bead.ui")
local kit = require("bead.kit")
local MONO, SANS = "JetBrains Mono", "Inter" -- both fall back to the system font when they are not installed
local W = 336 -- content width inside the panel

local function text(id, value, family, size, color, extra)
    local p = { id = id, text = value, family = family, font_size = size, height = math.ceil(size * 1.4), color = color or "onSurface" }
    for k, v in pairs(extra or {}) do p[k] = v end
    return ui.Text(p)
end
local function label(id, value) return text(id, string.upper(value), SANS, 10, "onSurfaceVariant", { font_weight = 650, width = "content" }) end
local function rule(id) return ui.Box { id = id, width = W, height = 1, fill = "outlineVariant" } end

-- A smooth made-up series: `n` values in 0..1 from a few sines.
local function series(n, seed, base, swing)
    local out = {}
    for i = 0, n - 1 do
        local v = base + swing * (math.sin(i * .41 + seed) * .6 + math.sin(i * 1.13 + seed * 2) * .3 + math.sin(i * 2.9 + seed) * .1)
        out[#out + 1] = math.clamp(v, .02, .98)
    end
    return out
end
local function points(values)
    local out = {}
    for i, v in values do out[i] = { (i - 1) / (#values - 1), 1 - v } end
    return out
end
local function chart(id, values, w, h, color)
    local line = points(values)
    local area = table.clone(line)
    table.insert(area, { 1, 1 })
    table.insert(area, { 0, 1 })
    local grid = {}
    for i = 1, 3 do
        grid[i] = ui.Box { id = id .. "-grid" .. i, position = "absolute", left = 0, top = math.floor(h * i / 4), width = w, height = 1,
            fill = ui.alpha("outlineVariant", .7) }
    end
    return ui.Box { id = id, width = w, height = h,
        grid[1], grid[2], grid[3],
        ui.Polyline { id = id .. "-area", position = "absolute", left = 0, top = 0, width = w, height = h, points = area, closed = true,
            stroke_width = 0, fill = ui.alpha(color, .16), color = ui.alpha(color, 0) },
        ui.Polyline { id = id .. "-line", position = "absolute", left = 0, top = 0, width = w, height = h, points = line,
            stroke_width = 2, color = color } }
end

local cpu = series(48, 1.3, .42, .3)
local cores = { .34, .18, .62, .27, .45, .12, .81, .22 }
local core_bars = { id = "cores", height = 34, gap = 6, align = "end" }
for i, v in cores do
    core_bars[i] = ui.Column { id = "core" .. i, width = 14, height = 34, gap = 2, align = "center", justify = "end",
        ui.Box { id = "core" .. i .. "-track", width = 8, height = 22, radius = 2, fill = "surfaceContainerHighest",
            ui.Box { id = "core" .. i .. "-fill", position = "absolute", left = 0, top = math.floor(22 * (1 - v)), width = 8,
                height = math.ceil(22 * v), radius = 2, fill = v > .7 and "tertiary" or "primary" } },
        text("core" .. i .. "-n", tostring(i - 1), MONO, 8, "outline", { width = 14, text_align = "center", height = 10 }) }
end

local function process(id, name, share, extra)
    local on = ui.resolve_for_check(ui.bind("selected")) == id
    return ui.Button { id = "proc-" .. id, width = W, height = 26, padding = 0, radius = 6, fill = on and "surfaceContainerHigh" or "transparent",
        hover_fill = "surfaceContainerHigh", aria_label = name, on_activate = ui.action("select", id),
        ui.Row { id = "row", width = W, height = 26, gap = 10, padding_left = 6, padding_right = 6, align = "center",
            text("name", name, MONO, 12, on and "primary" or "onSurface", { width = 0, grow = 1 }),
            text("extra", extra, MONO, 11, "onSurfaceVariant", { width = "content" }),
            kit.LevelMeter { id = "meter", value = share / 30, width = 56, height = 4, track = "surfaceContainerHighest", ink = "secondary" },
            text("share", string.format("%4.1f%%", share), MONO, 12, "onSurface", { width = 46, text_align = "right" }) } }
end

local panel = ui.Column { id = "panel", width = W + 32, padding = 16, gap = 10, radius = 18, fill = ui.alpha("surface", .86),
    border_width = 1, border_color = ui.alpha("onSurface", .08), shadow = { blur = 18, dy = 6, alpha = .45 },
    ui.Row { id = "head", width = W, height = 20, gap = 8, align = "center",
        ui.Box { id = "live", width = 8, height = 8, radius = 4, fill = ui.alpha("primary", ui.pulse("live", 1.6, .35, 1)) },
        text("host", "workstation", MONO, 13, "onSurface", { width = 0, grow = 1, font_weight = 600 }),
        text("uptime", "up 3d 4h 12m", MONO, 11, "onSurfaceVariant", { width = "content" }) },
    rule("r1"),
    ui.Row { id = "cpu-head", width = W, height = 56, align = "end", gap = 10,
        ui.Column { id = "cpu-figure", width = 0, grow = 1, label("cpu-label", "Processor  ·  3.8 GHz  ·  52 °C"),
            text("cpu-value", "23%", MONO, 30, "onSurface", { font_weight = 600, height = 40 }) },
        ui.Row(core_bars) },
    chart("cpu-chart", cpu, W, 56, "primary"),
    rule("r2"),
    ui.Row { id = "memory", width = W, height = 72, gap = 16, align = "center",
        ui.Box { id = "ring", width = 72, height = 72,
            ui.Arc { id = "ring-track", position = "absolute", left = 0, top = 0, width = 72, height = 72, start_angle = -90, sweep_angle = 360,
                stroke_width = 7, color = "surfaceContainerHighest" },
            ui.Arc { id = "ring-value", position = "absolute", left = 0, top = 0, width = 72, height = 72, start_angle = -90,
                sweep_angle = 360 * .41, stroke_width = 7, color = "secondary" },
            text("ring-text", "41%", MONO, 15, "onSurface", { position = "absolute", left = 0, top = 26, width = 72, height = 21,
                text_align = "center", font_weight = 600 }) },
        ui.Column { id = "memory-text", width = 0, grow = 1, gap = 5,
            label("memory-label", "Memory"),
            text("memory-value", "6.6 / 16.0 GiB", MONO, 15, "onSurface", { font_weight = 600 }),
            ui.Row { id = "memory-split", width = 248, height = 6, gap = 2,
                ui.Box { id = "used", width = math.floor(248 * .41), height = 6, radius = 3, fill = "secondary" },
                ui.Box { id = "cache", width = math.floor(248 * .22), height = 6, radius = 3, fill = ui.alpha("secondary", .45) },
                ui.Box { id = "free", width = 0, grow = 1, height = 6, radius = 3, fill = "surfaceContainerHighest" } },
            text("memory-key", "used 6.6  cache 3.5  swap 0.2", MONO, 10, "onSurfaceVariant") } },
    rule("r3"),
    ui.Row { id = "network", width = W, height = 58, gap = 16,
        ui.Column { id = "down", width = 160, gap = 2, label("down-label", "Download"),
            text("down-value", "2.4 MB/s", MONO, 14, "secondary", { font_weight = 600 }),
            chart("down-chart", series(32, 4.1, .45, .35), 160, 18, "secondary") },
        ui.Column { id = "up", width = 160, gap = 2, label("up-label", "Upload"),
            text("up-value", "310 KB/s", MONO, 14, "tertiary", { font_weight = 600 }),
            chart("up-chart", series(32, 2.7, .3, .25), 160, 18, "tertiary") } },
    rule("r4"),
    ui.Row { id = "disks", width = W, height = 34, gap = 16,
        ui.Column { id = "disk-root", width = 160, gap = 6,
            ui.Row { id = "root-row", height = 14, label("root-label", "/"), text("root-value", "  62% of 512 G", MONO, 10, "onSurfaceVariant", { width = "content", height = 14 }) },
            kit.LevelMeter { id = "root-meter", value = .62, width = 160, height = 5, track = "surfaceContainerHighest", ink = "primary" } },
        ui.Column { id = "disk-home", width = 160, gap = 6,
            ui.Row { id = "home-row", height = 14, label("home-label", "/home"), text("home-value", "  38% of 2 T", MONO, 10, "onSurfaceVariant", { width = "content", height = 14 }) },
            kit.LevelMeter { id = "home-meter", value = .38, width = 160, height = 5, track = "surfaceContainerHighest", ink = "primary" } } },
    rule("r5"),
    ui.Column { id = "processes", width = W, gap = 2,
        process("cargo", "cargo", 18.6, "4 threads"), process("browser", "browser", 9.2, "212 MiB"),
        process("compositor", "compositor", 3.1, "88 MiB"), process("bead", "bead", 0.3, "24 MiB") },
}

return ui.Row { id = "layer", width = "fill", height = "fill", fill = "transparent", input = "children",
    padding_left = 16, padding_top = 16, align = "start", panel }
