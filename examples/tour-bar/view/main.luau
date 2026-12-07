-- SPDX-License-Identifier: MIT
-- A minimal top bar in a terminal style: one monospace face, an inverse block for the focused workspace,
-- phosphor green on near-black and a block cursor that blinks on and off with the clock's seconds tick
-- (`cursor_on` in behavior.luau; `ui.pick` swaps the fill without rerunning this view, and nothing is drawn
-- between ticks). Workspaces, the prompt and the readings on the right are demo data; the clock is the
-- desktop clock service. Click a workspace to focus it, or the clock for `cal`.
local ui = require("bead.ui")
local MONO = "JetBrains Mono" -- any monospace face works; without it Bead falls back to the system font
local SIZE = 13

local function t(id, text, color)
    return ui.Text { id = id, text = text, family = MONO, font_size = SIZE, width = "content", height = 18, color = color }
end
local function reading(id, label, value, extra)
    return ui.Row { id = id, height = 18, gap = 6, align = "center",
        t(id .. "-label", label, "onSurfaceVariant"), t(id .. "-value", value, "onSurface"), extra }
end
local function sep(n) return t("sep" .. n, "│", "outlineVariant") end

local focused = ui.resolve_for_check(ui.bind("focused"))
local busy = { true, true, true, false, false }
local function workspace(n)
    local on = n == focused
    return ui.Button { id = "ws" .. n, text = tostring(n), family = MONO, font_size = SIZE, width = 24, height = 22, padding = 0,
        padding_top = 2, radius = 0, text_align = "center", fill = on and "primary" or "transparent",
        hover_fill = on and "primary" or ui.alpha("primary", .16), color = on and "onPrimary" or (busy[n] and "onSurface" or "outline"),
        on_activate = ui.action("focus", n) }
end

return ui.Column { id = "bar", width = "fill", height = "fill", fill = ui.alpha("surface", .9),
    ui.Row { id = "line", width = "fill", height = 33, align = "center", gap = 14, padding_left = 10, padding_right = 6,
        ui.Row { id = "workspaces", height = 22, gap = 2, align = "center",
            workspace(1), workspace(2), workspace(3), workspace(4), workspace(5) },
        ui.Row { id = "prompt", width = 0, grow = 1, height = 18, gap = 0, align = "center",
            t("cwd", "~/src/bead ", "tertiary"), t("git", "git:(", "outline"), t("branch", "main", "secondary"),
            t("git-end", ") ", "outline"), t("cmd", "nvim view/main.luau ", "onSurfaceVariant"),
            ui.Box { id = "cursor", width = 8, height = 16, radius = 0,
                fill = ui.alpha("primary", ui.animated("cursor", ui.pick(ui.bind("cursor_on"), .9, 0), 0, "linear")) } },
        ui.Row { id = "readings", height = 18, gap = 10, align = "center",
            reading("cpu", "cpu", "12%", t("cpu-spark", "▁▂▄▃▅▆▃▂", "primary")), sep(1),
            reading("mem", "mem", "6.2G"), sep(2),
            reading("net", "net", "↓2.4M ↑310K"), sep(3),
            reading("vol", "vol", "62%"), sep(4),
            reading("bat", "bat", "86%+") },
        ui.Button { id = "clock", width = 74, height = 24, padding = 0, radius = 0, fill = "transparent",
            hover_fill = ui.alpha("primary", .16), on_activate = ui.action("panel.toggle", "cal"),
            ui.Row { id = "clock-row", width = 74, height = 24, align = "center", justify = "center",
                t("clock-l", "[", "outline"), t("clock-time", ui.bind("desktop.clock"), "primary"), t("clock-r", "]", "outline") } } },
    ui.Box { id = "rule", width = "fill", height = 1, fill = "outlineVariant" },
}
